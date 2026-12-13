use std::ffi::OsStr;
use std::io::ErrorKind;

use bytes::Bytes;

use super::*;
use crate::mirror::open_file::{FileOpen, OpenedRead, WriteSync};
use crate::mirror::path_check::PathCheckError;
use crate::mirror::symbols_cache::{EntryName, ResolvedPath, SymbolsCache};

fn resolve_child(root: &Path, name: &str) -> ResolvedPath {
    let symbols = SymbolsCache::new(root.to_path_buf());
    let root_path = symbols.resolve(SymbolsCache::ROOT_ID).unwrap();
    let id = symbols.get_or_insert(&root_path, EntryName::new(OsStr::new(name)).unwrap());
    symbols.resolve(id).unwrap()
}

fn resolve_root(root: &Path) -> ResolvedPath {
    SymbolsCache::new(root.to_path_buf())
        .resolve(SymbolsCache::ROOT_ID)
        .unwrap()
}

fn unwrap_io(error: PathCheckError) -> io::Error {
    match error {
        PathCheckError::Io(error) => error,
        other => panic!("expected PathCheckError::Io, got {other:?}"),
    }
}

impl OccupiedEntry {
    pub(in crate::mirror) const fn file(&self) -> &OpenFile {
        &self.file
    }
}

impl VacantEntry {
    fn insert(self, file: &OpenFile) -> Option<OccupiedEntry> {
        let sync_failed = match self.shared.publish(self.handle, self.generation, file) {
            PublishOutcome::Clean => false,
            PublishOutcome::SyncFailed => true,
            PublishOutcome::NotCached => return None,
        };
        Some(OccupiedEntry {
            file: file.clone(),
            shared: self.shared,
            handle: self.handle,
            sync_failed,
            guard: self.guard,
        })
    }
}

async fn miss(cache: &FileCache, id: FileHandleU64) -> VacantEntry {
    let Lookup::Miss(entry) = cache.lookup(id).await else {
        panic!("expected a cache miss");
    };
    entry
}

async fn open_test_file(path: PathBuf) -> OpenFile {
    tokio::task::spawn_blocking(move || {
        std::fs::write(&path, b"data").unwrap();
        let FileOpen::Opened(OpenedRead { file, .. }) =
            OpenFile::open_and_read_blocking(path, 0, 0).unwrap()
        else {
            panic!("expected a regular file");
        };
        file
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn cold_read_returns_data_and_caches_only_regular_descriptors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"data").unwrap();
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);
    let FileOpen::Opened(chunk) = miss(&cache, id)
        .await
        .open_and_read(resolve_child(dir.path(), "file"), 1, 8)
        .await
        .unwrap()
    else {
        panic!("expected to read the regular file");
    };
    assert_eq!(chunk.data, b"ata"[..]);
    assert!(chunk.eof);
    assert!(matches!(cache.lookup(id).await, Lookup::Hit(_)));

    let directory = FileHandleU64::new(3);
    let error = unwrap_io(
        miss(&cache, directory)
            .await
            .open_and_read(resolve_root(dir.path()), 0, 1)
            .await
            .unwrap_err(),
    );
    assert_eq!(error.kind(), ErrorKind::IsADirectory);
    assert!(matches!(cache.lookup(directory).await, Lookup::Miss(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn cold_read_follows_symlinks_without_caching_them() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file"), b"data").unwrap();
    let path = dir.path().join("link");
    std::os::unix::fs::symlink("file", &path).unwrap();
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);
    let FileOpen::Opened(chunk) = miss(&cache, id)
        .await
        .open_and_read(resolve_child(dir.path(), "link"), 0, 4)
        .await
        .unwrap()
    else {
        panic!("expected to read the symlink target");
    };
    assert_eq!(chunk.data, b"data"[..]);
    assert!(matches!(cache.lookup(id).await, Lookup::Miss(_)));
}

#[tokio::test]
async fn cold_write_to_a_path_with_recorded_failure_is_durable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);
    let file = failed_file(path.clone()).await;
    cache.shared.retire(id, &file);
    drop(file);

    let FileOpen::Opened(written) = miss(&cache, id)
        .await
        .open_and_write(
            resolve_child(dir.path(), "file"),
            0,
            Bytes::from_static(b"new"),
            WriteSync::Deferred,
        )
        .await
        .unwrap()
    else {
        panic!("expected to write the regular file");
    };
    assert_eq!(written.sync, WriteSync::Durable);
    assert_eq!(std::fs::read(path).unwrap(), b"newa");
    assert!(matches!(cache.lookup_writable(id).await, Lookup::Hit(_)));
}

#[cfg(unix)]
#[tokio::test]
async fn failed_cold_write_retires_the_published_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"data").unwrap();
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);
    let write = miss(&cache, id).await;
    let older = miss(&cache, id).await;

    // The offset is -1 when passed to pwrite's signed off_t.
    let Err(error) = write
        .open_and_write(
            resolve_child(dir.path(), "file"),
            u64::MAX,
            Bytes::from_static(b"new"),
            WriteSync::Deferred,
        )
        .await
    else {
        panic!("expected the positional write to fail");
    };
    assert_eq!(unwrap_io(error).kind(), ErrorKind::InvalidInput);
    assert_eq!(std::fs::read(&path).unwrap(), b"data");
    assert!(matches!(cache.lookup(id).await, Lookup::Miss(_)));
    assert!(!cache.shared.has_sync_failed(id, &path));

    // Retiring a published entry invalidates slots obtained before the write.
    assert!(older.insert(&open_test_file(path).await).is_none());
}

#[tokio::test]
async fn cold_commit_distinguishes_open_errors_from_recorded_sync_failures() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);
    let missing = miss(&cache, id)
        .await
        .open_and_sync(resolve_child(dir.path(), "file"))
        .await;
    assert_eq!(unwrap_io(missing.unwrap_err()).kind(), ErrorKind::NotFound);
    assert!(!cache.shared.has_sync_failed(id, &path));

    std::fs::write(&path, b"data").unwrap();
    assert!(matches!(
        miss(&cache, id)
            .await
            .open_and_sync(resolve_child(dir.path(), "file"))
            .await
            .unwrap(),
        FileOpen::Opened(())
    ));
    let file = failed_file(path.clone()).await;
    cache.shared.retire(id, &file);
    drop(file);
    std::fs::remove_file(&path).unwrap();

    let failed = miss(&cache, id)
        .await
        .open_and_sync(resolve_child(dir.path(), "file"))
        .await;
    assert_eq!(
        unwrap_io(failed.unwrap_err()).to_string(),
        "writeback sync failed"
    );
}

#[tokio::test]
async fn hits_reuse_the_file_and_capacity_evicts_the_least_recently_used() {
    let dir = tempfile::tempdir().unwrap();
    let file = open_test_file(dir.path().join("original")).await;
    let other = open_test_file(dir.path().join("replacement")).await;
    let cache = FileCache::with_limits(
        DEFAULT_IDLE_TIMEOUT,
        NonZeroUsize::new(2).unwrap(),
        NamespaceLock::new(),
    );
    let first = FileHandleU64::new(2);
    let second = FileHandleU64::new(3);
    let third = FileHandleU64::new(4);
    let first_open = miss(&cache, first).await;
    let racing_open = miss(&cache, first).await;
    first_open.insert(&file);
    miss(&cache, second).await.insert(&other);
    racing_open.insert(&other);
    assert_eq!(file.strong_count(), 1);
    assert!(matches!(cache.lookup(second).await, Lookup::Hit(_)));
    {
        let mut state = cache.shared.state.lock().unwrap();
        let now = Instant::now();
        for (id, seconds) in [(first, 2), (second, 1)] {
            state.entries.get_mut(&id).unwrap().last_used =
                now.checked_sub(Duration::from_secs(seconds)).unwrap();
        }
    }

    let Lookup::Hit(found) = cache.lookup(first).await else {
        panic!("expected a cache hit");
    };
    assert!(other.ptr_eq(found.file()));
    drop(found);

    miss(&cache, third).await.insert(&other);
    assert!(matches!(cache.lookup(first).await, Lookup::Hit(_)));
    assert!(matches!(cache.lookup(second).await, Lookup::Miss(_)));
    assert!(matches!(cache.lookup(third).await, Lookup::Hit(_)));
}

#[tokio::test]
async fn reaper_releases_unused_files_before_lookup_misses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let file = open_test_file(path).await;
    let idle_timeout = Duration::from_millis(40);
    let cache = FileCache::with_limits(idle_timeout, DEFAULT_MAX_CAPACITY, NamespaceLock::new());
    let idle = FileHandleU64::new(2);
    miss(&cache, idle).await.insert(&file);
    let inserted_at = cache.shared.state.lock().unwrap().entries[&idle].last_used;

    tokio::time::timeout(Duration::from_secs(2), async {
        while file.strong_count() != 1 {
            tokio::time::sleep(idle_timeout / 2).await;
        }
    })
    .await
    .expect("reaper should release the idle file without a lookup");
    assert!(inserted_at.elapsed() >= idle_timeout);
    assert!(matches!(cache.lookup(idle).await, Lookup::Miss(_)));
    assert_eq!(file.strong_count(), 1);
}

#[tokio::test]
async fn a_hit_refreshes_an_idle_entry_before_it_is_reaped() {
    let dir = tempfile::tempdir().unwrap();
    let file = open_test_file(dir.path().join("file")).await;
    let idle_timeout = Duration::from_secs(1);
    let cache = FileCache::with_limits(idle_timeout, DEFAULT_MAX_CAPACITY, NamespaceLock::new());
    let id = FileHandleU64::new(2);
    miss(&cache, id).await.insert(&file);
    let previous_use = {
        let mut state = cache.shared.state.lock().unwrap();
        let original_use = Instant::now().checked_sub(idle_timeout).unwrap();
        state.entries.get_mut(&id).unwrap().last_used = original_use;
        original_use
    };

    assert!(matches!(cache.lookup(id).await, Lookup::Hit(_)));
    let after_hit = Instant::now();
    let expired = {
        let mut state = cache.shared.state.lock().unwrap();
        assert!(state.entries[&id].last_used > previous_use);
        state.take_expired(after_hit, idle_timeout)
    };
    assert!(expired.is_empty());
    let expired = {
        let mut state = cache.shared.state.lock().unwrap();
        state.take_expired(after_hit + idle_timeout, idle_timeout)
    };
    let [expired] = expired.as_slice() else {
        panic!("expected the idle file to be reaped");
    };
    assert!(file.ptr_eq(&expired.file));
}

#[tokio::test]
async fn retirement_rejects_older_insertion_slots() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let file = open_test_file(path).await;
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);

    let entry = miss(&cache, id).await;
    let occupied = miss(&cache, id).await.insert(&file).unwrap();
    occupied.shared.retire(id, occupied.file());
    drop(occupied);
    assert!(entry.insert(&file).is_none());

    assert_eq!(file.strong_count(), 1);
    assert!(matches!(cache.lookup(id).await, Lookup::Miss(_)));
}

#[tokio::test]
async fn cancelled_replacement_still_orders_child_failure_after_bookkeeping() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new");
    let child = path.join("child");
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, wait) = tokio::sync::oneshot::channel();
    let mut replacement = Box::pin(cache.with_replaced_path(path, |path, _| async move {
        tokio::fs::create_dir(path).await.unwrap();
        entered.send(()).unwrap();
        wait.await.unwrap();
        Ok::<_, ()>(())
    }));
    assert_pending(replacement.as_mut());
    started.await.unwrap();
    drop(replacement);

    let mut lookup = std::pin::pin!(cache.lookup(id));
    assert_pending(lookup.as_mut());
    release.send(()).unwrap();
    let Lookup::Miss(slot) = lookup.await else {
        panic!("expected a cache miss");
    };
    let failed = failed_file(child).await;
    let occupied = slot.insert(&failed).unwrap();
    let HitWrite::Stale(_) = occupied
        .write_if_same(0, &Bytes::new(), WriteSync::Deferred)
        .await
        .unwrap()
    else {
        panic!("expected a descriptor with a sync failure to be retired");
    };
    assert!(cache.shared.has_sync_failed(id, failed.path()));
}

fn assert_pending<T>(future: std::pin::Pin<&mut impl Future<Output = T>>) {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(future.poll(&mut cx).is_pending());
}

#[tokio::test]
async fn invalidating_multiple_paths_evicts_descendants_but_not_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let cache = FileCache::new(NamespaceLock::new());
    let mut files = Vec::new();
    for (id, name) in [
        (2, "dir/file"),
        (3, "dir/nested/file"),
        (4, "dir2/file"),
        (5, "other/file"),
    ] {
        let handle = FileHandleU64::new(id);
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = open_test_file(path).await;
        miss(&cache, handle).await.insert(&file);
        files.push(file);
    }

    let path = dir.path().join("dir");
    let other = dir.path().join("other");
    cache
        .with_renamed_paths(path, other, |_, _, _| async move {
            assert_eq!(files[0].strong_count(), 1);
            assert_eq!(files[1].strong_count(), 1);
            assert_eq!(files[3].strong_count(), 1);
            assert_eq!(files[2].strong_count(), 2);
            Ok::<_, ()>(RenameOutcome::Renamed)
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn stale_read_entries_cannot_evict_or_downgrade_a_writable_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let read_only = open_test_file(path.clone()).await;
    let FileOpen::Opened(writable) = OpenFile::open_write_blocking(path).unwrap() else {
        panic!("expected a writable descriptor");
    };
    let cache = FileCache::new(NamespaceLock::new());
    let id = FileHandleU64::new(2);
    let racing_read = miss(&cache, id).await;
    let stale = miss(&cache, id).await.insert(&read_only).unwrap();
    let Lookup::Miss(upgrade) = cache.lookup_writable(id).await else {
        panic!("expected a slot to upgrade the read-only descriptor");
    };
    let Lookup::Miss(racing_write) = cache.lookup_writable(id).await else {
        panic!("expected a second slot before the upgrade");
    };
    let FileOpen::Opened(other) =
        OpenFile::open_write_blocking(writable.path().to_path_buf()).unwrap()
    else {
        panic!("expected a second writable descriptor");
    };
    upgrade.insert(&writable).unwrap();

    assert!(racing_write.insert(&other).is_none());
    assert_eq!(other.strong_count(), 1);
    assert!(racing_read.insert(&read_only).is_none());
    let permissions = std::fs::metadata(writable.path()).unwrap().permissions();
    let mut restricted = permissions.clone();
    restricted.set_readonly(true);
    std::fs::set_permissions(writable.path(), restricted).unwrap();
    let outcome = stale.read_if_same(0, 1).await;
    std::fs::set_permissions(writable.path(), permissions).unwrap();
    let HitRead::Stale(reopen) = outcome.unwrap() else {
        panic!("expected the descriptor to be stale after the permissions change");
    };
    assert!(reopen.insert(&read_only).is_none());
    let Lookup::Hit(current) = cache.lookup_writable(id).await else {
        panic!("expected the writable descriptor to stay cached");
    };
    assert!(current.file().ptr_eq(&writable));
}

async fn failed_file(path: PathBuf) -> OpenFile {
    tokio::task::spawn_blocking(move || {
        std::fs::write(&path, b"data").unwrap();
        let FileOpen::Opened(file) = OpenFile::open_write_blocking(path).unwrap() else {
            panic!("expected a writable descriptor");
        };
        file.fail_next_sync();
        assert!(file.clone().begin_sync().run().is_err());
        file
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn every_descriptor_removal_preserves_its_sync_failure() {
    let dir = tempfile::tempdir().unwrap();
    let failed = failed_file(dir.path().join("failed")).await;
    let other = open_test_file(dir.path().join("other")).await;
    let id = FileHandleU64::new(2);
    for removal in ["uncached", "retire", "reopen", "lru", "idle"] {
        let cache = FileCache::with_limits(
            DEFAULT_IDLE_TIMEOUT,
            NonZeroUsize::MIN,
            NamespaceLock::new(),
        );
        if removal == "uncached" {
            cache.shared.retire(id, &failed);
        } else {
            let occupied = miss(&cache, id).await.insert(&failed).unwrap();
            match removal {
                "retire" => {
                    cache.shared.retire(id, &failed);
                }
                "reopen" => {
                    let HitWrite::Stale(reopen) = occupied
                        .write_if_same(0, &Bytes::new(), WriteSync::Deferred)
                        .await
                        .unwrap()
                    else {
                        panic!("expected a descriptor with a sync failure to be retired");
                    };
                    drop(reopen.insert(&other).unwrap());
                }
                "lru" => drop(
                    miss(&cache, FileHandleU64::new(3))
                        .await
                        .insert(&other)
                        .unwrap(),
                ),
                "idle" => {
                    let expired =
                        cache.shared.state.lock().unwrap().take_expired(
                            Instant::now() + DEFAULT_IDLE_TIMEOUT,
                            DEFAULT_IDLE_TIMEOUT,
                        );
                    assert_eq!(expired.len(), 1);
                }
                _ => unreachable!(),
            }
        }
        assert!(
            cache.shared.has_sync_failed(id, failed.path()),
            "failure lost by removal {removal}"
        );
        assert!(matches!(cache.lookup_writable(id).await, Lookup::Miss(_)));
    }
}

#[tokio::test]
async fn only_successful_path_invalidation_clears_failures() {
    let dir = tempfile::tempdir().unwrap();
    let below = dir.path().join("below");
    std::fs::create_dir(&below).unwrap();
    let file = failed_file(below.join("file")).await;
    let sibling = failed_file(dir.path().join("sibling")).await;
    let id = FileHandleU64::new(2);
    let sibling_id = FileHandleU64::new(4);
    let cache = FileCache::new(NamespaceLock::new());
    cache.shared.retire(sibling_id, &sibling);
    miss(&cache, id).await.insert(&file).unwrap();
    let result = cache
        .with_replaced_path(below.clone(), |_, _| {
            std::future::ready(Err::<(), _>("failed mutation"))
        })
        .await;
    assert_eq!(result, Err("failed mutation"));
    assert!(matches!(cache.lookup(id).await, Lookup::Miss(_)));
    assert!(cache.shared.has_sync_failed(id, file.path()));

    cache
        .with_replaced_path(below, |_, _| std::future::ready(Ok::<_, ()>(())))
        .await
        .unwrap();
    assert!(!cache.shared.has_sync_failed(id, file.path()));
    assert!(cache.shared.has_sync_failed(sibling_id, sibling.path()));
}

#[tokio::test]
async fn rename_relocates_source_failures() {
    for suffix in ["", "file"] {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a");
        let to = dir.path().join("b");
        if !suffix.is_empty() {
            std::fs::create_dir(&from).unwrap();
            std::fs::create_dir(&to).unwrap();
        }
        let file_path = |path: &Path| {
            if suffix.is_empty() {
                path.to_path_buf()
            } else {
                path.join(suffix)
            }
        };
        let source = failed_file(file_path(&from)).await;
        let dest_path = file_path(&to);
        let cache = FileCache::new(NamespaceLock::new());
        let source_id = FileHandleU64::new(2);
        let dest_id = FileHandleU64::new(3);
        cache.shared.retire(source_id, &source);
        for (from, to, old, moved) in [
            (&from, &to, source.path(), dest_path.as_path()),
            (&to, &from, dest_path.as_path(), source.path()),
            (&from, &to, source.path(), dest_path.as_path()),
        ] {
            cache
                .with_renamed_paths(from.clone(), to.clone(), |_, _, _| {
                    std::future::ready(Ok::<_, ()>(RenameOutcome::Renamed))
                })
                .await
                .unwrap();
            assert!(!cache.shared.has_sync_failed(source_id, old));
            assert!(cache.shared.has_sync_failed(dest_id, moved));
        }
        cache
            .with_replaced_path(to, |_, _| std::future::ready(Ok::<_, ()>(())))
            .await
            .unwrap();
        assert!(!cache.shared.has_sync_failed(dest_id, &dest_path));
    }
}
