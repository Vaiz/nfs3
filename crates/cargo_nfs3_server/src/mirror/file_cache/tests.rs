use std::path::PathBuf;

use super::*;
use crate::mirror::open_file::WriteOpen;

fn miss(cache: &FileCache, id: FileHandleU64) -> VacantEntry<'_> {
    let Lookup::Miss(entry) = cache.lookup(id) else {
        panic!("expected a cache miss");
    };
    entry
}

async fn open_test_file(path: PathBuf) -> OpenFile {
    std::fs::write(&path, b"data").unwrap();
    OpenFile::open_read(path).await.unwrap()
}

#[tokio::test]
async fn invalidation_does_not_panic_twice_during_unwind() {
    let cache = FileCache::new();
    let paths = [Path::new("file")];
    let unwind = std::panic::catch_unwind(|| {
        let _invalidation = PathInvalidation::new(&cache, &paths);
        let _state = cache.state.lock().unwrap();
        panic!("poison the cache");
    });
    assert!(unwind.is_err());
    assert!(cache.state.is_poisoned());
}

#[tokio::test]
async fn hits_reuse_the_file_and_capacity_evicts_the_least_recently_used() {
    let dir = tempfile::tempdir().unwrap();
    let file = open_test_file(dir.path().join("original")).await;
    let other = open_test_file(dir.path().join("replacement")).await;
    let cache = FileCache::with_limits(DEFAULT_IDLE_TIMEOUT, NonZeroUsize::new(2).unwrap());
    let first = FileHandleU64::new(2);
    let second = FileHandleU64::new(3);
    let third = FileHandleU64::new(4);
    let first_open = miss(&cache, first);
    let racing_open = miss(&cache, first);
    first_open.insert(&file);
    miss(&cache, second).insert(&other);
    racing_open.insert(&other);
    assert_eq!(file.strong_count(), 1);
    assert!(matches!(cache.lookup(second), Lookup::Hit(_)));
    {
        let mut state = cache.state.lock().unwrap();
        let now = Instant::now();
        for (id, seconds) in [(first, 2), (second, 1)] {
            state.entries.get_mut(&id).unwrap().last_used =
                now.checked_sub(Duration::from_secs(seconds)).unwrap();
        }
    }

    let Lookup::Hit(found) = cache.lookup(first) else {
        panic!("expected a cache hit");
    };
    assert!(other.ptr_eq(found.file()));
    drop(found);

    miss(&cache, third).insert(&other);
    assert!(matches!(cache.lookup(first), Lookup::Hit(_)));
    assert!(matches!(cache.lookup(second), Lookup::Miss(_)));
    assert!(matches!(cache.lookup(third), Lookup::Hit(_)));
}

#[tokio::test]
async fn reaper_releases_unused_files_before_lookup_misses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let file = open_test_file(path).await;
    let idle_timeout = Duration::from_millis(40);
    let cache = FileCache::with_limits(idle_timeout, DEFAULT_MAX_CAPACITY);
    let idle = FileHandleU64::new(2);
    miss(&cache, idle).insert(&file);
    let inserted_at = cache.state.lock().unwrap().entries[&idle].last_used;

    tokio::time::timeout(Duration::from_secs(2), async {
        while file.strong_count() != 1 {
            tokio::time::sleep(idle_timeout / 2).await;
        }
    })
    .await
    .expect("reaper should release the idle file without a lookup");
    assert!(inserted_at.elapsed() >= idle_timeout);
    assert!(matches!(cache.lookup(idle), Lookup::Miss(_)));
    assert_eq!(file.strong_count(), 1);
}

#[tokio::test]
async fn a_hit_refreshes_an_idle_entry_before_it_is_reaped() {
    let dir = tempfile::tempdir().unwrap();
    let file = open_test_file(dir.path().join("file")).await;
    let idle_timeout = Duration::from_secs(1);
    let cache = FileCache::with_limits(idle_timeout, DEFAULT_MAX_CAPACITY);
    let id = FileHandleU64::new(2);
    miss(&cache, id).insert(&file);
    let previous_use = {
        let mut state = cache.state.lock().unwrap();
        let original_use = Instant::now().checked_sub(idle_timeout).unwrap();
        state.entries.get_mut(&id).unwrap().last_used = original_use;
        original_use
    };

    assert!(matches!(cache.lookup(id), Lookup::Hit(_)));
    let after_hit = Instant::now();
    let expired = {
        let mut state = cache.state.lock().unwrap();
        assert!(state.entries[&id].last_used > previous_use);
        state.take_expired(after_hit, idle_timeout)
    };
    assert!(expired.is_empty());
    let expired = {
        let mut state = cache.state.lock().unwrap();
        state.take_expired(after_hit + idle_timeout, idle_timeout)
    };
    let [expired] = expired.as_slice() else {
        panic!("expected the idle file to be reaped");
    };
    assert!(file.ptr_eq(&expired.file));
}

#[tokio::test]
async fn both_invalidations_reject_concurrent_inserts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let file = open_test_file(path).await;
    let cache = FileCache::new();
    let id = FileHandleU64::new(2);

    let entry = miss(&cache, id);
    miss(&cache, id).insert(&file).unwrap().remove();
    assert!(entry.insert(&file).is_none());

    let entry = miss(&cache, id);
    let paths = [file.path()];
    let racing_entry = cache
        .with_invalidated_paths(&paths, async {
            assert!(entry.insert(&file).is_none());
            let racing_entry = miss(&cache, id);
            miss(&cache, id).insert(&file);
            assert!(matches!(cache.lookup(id), Lookup::Hit(_)));
            racing_entry
        })
        .await;
    assert_eq!(file.strong_count(), 1);
    assert!(racing_entry.insert(&file).is_none());
    assert!(matches!(cache.lookup(id), Lookup::Miss(_)));
}

#[tokio::test]
async fn cancellation_evicts_files_cached_during_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let file = open_test_file(dir.path().join("file")).await;
    let cache = FileCache::new();
    let id = FileHandleU64::new(2);
    let paths = [file.path()];
    let was_cached = {
        let mut mutation = std::pin::pin!(cache.with_invalidated_paths(&paths, async {
            miss(&cache, id).insert(&file);
            std::future::pending::<()>().await;
        }));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(mutation.as_mut().poll(&mut cx).is_pending());
        matches!(cache.lookup(id), Lookup::Hit(_))
    };
    assert!(was_cached);
    assert!(matches!(cache.lookup(id), Lookup::Miss(_)));
    assert_eq!(file.strong_count(), 1);
}

#[tokio::test]
async fn invalidating_multiple_paths_evicts_descendants_but_not_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let cache = FileCache::new();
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
        miss(&cache, handle).insert(&file);
        files.push(file);
    }

    let path = dir.path().join("dir");
    let other = dir.path().join("other");
    let paths: [&Path; 2] = [&path, &other];
    cache
        .with_invalidated_paths(&paths, async {
            assert_eq!(files[0].strong_count(), 1);
            assert_eq!(files[1].strong_count(), 1);
            assert_eq!(files[3].strong_count(), 1);
            assert!(matches!(
                cache.lookup(FileHandleU64::new(4)),
                Lookup::Hit(_)
            ));
        })
        .await;
}

#[tokio::test]
async fn stale_read_entries_cannot_evict_or_downgrade_a_writable_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file");
    let read_only = open_test_file(path.clone()).await;
    let WriteOpen::Opened(writable) = OpenFile::open_write(path).await.unwrap() else {
        panic!("expected a writable descriptor");
    };
    let cache = FileCache::new();
    let id = FileHandleU64::new(2);
    let racing_read = miss(&cache, id);
    let stale = miss(&cache, id).insert(&read_only).unwrap();
    let Lookup::Hit(failed_read) = cache.lookup(id) else {
        panic!("expected a read-only hit");
    };
    let Lookup::Miss(upgrade) = cache.lookup_writable(id) else {
        panic!("expected a slot to upgrade the read-only descriptor");
    };
    upgrade.insert(&writable).unwrap();

    assert!(racing_read.insert(&read_only).is_none());
    assert!(stale.evict_for_reopen().insert(&read_only).is_none());
    failed_read.remove();
    let Lookup::Hit(current) = cache.lookup_writable(id) else {
        panic!("expected the writable descriptor to stay cached");
    };
    assert!(current.file().ptr_eq(&writable));
}
