use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nfs3_server::vfs::FileHandleU64;

use super::OpenFile;

const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_MAX_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();

/// A reusable open file or an opportunity to cache a newly opened one.
#[derive(Debug)]
pub(super) enum Lookup<'a> {
    Hit(OpenFile),
    Miss(VacantEntry<'a>),
}

/// Single-use insertion slot for a handle at the generation observed on a miss.
#[derive(Debug)]
#[must_use]
pub(super) struct VacantEntry<'a> {
    cache: &'a FileCache,
    handle: FileHandleU64,
    generation: u64,
}

impl VacantEntry<'_> {
    /// Caches the file unless invalidation changed the generation since the miss.
    pub(super) fn insert(self, file: OpenFile) {
        let capacity = self.cache.max_capacity.get();
        let idle_timeout = self.cache.idle_timeout;
        let mut expired = Vec::new();
        let (evicted, replaced) = {
            let mut state = self.cache.state.lock().expect("lock is poisoned");
            if state.generation != self.generation {
                drop(state);
                return;
            }

            let now = Instant::now();
            let mut evicted = None;
            if !state.entries.contains_key(&self.handle) && state.entries.len() >= capacity {
                expired = state.take_expired(now, idle_timeout);
                if state.entries.len() >= capacity
                    && let Some(least_recent) = state
                        .entries
                        .iter()
                        .min_by_key(|(_, entry)| entry.last_used)
                        .map(|(handle, _)| *handle)
                {
                    evicted = state.entries.remove(&least_recent);
                }
            }
            let replaced = state.entries.insert(
                self.handle,
                CachedFile {
                    file,
                    last_used: now,
                },
            );
            (evicted, replaced)
        };
        drop((expired, evicted, replaced));
    }
}

#[derive(Debug)]
#[must_use]
struct PathInvalidation<'a> {
    cache: &'a FileCache,
    paths: &'a [&'a Path],
}

impl<'a> PathInvalidation<'a> {
    fn new(cache: &'a FileCache, paths: &'a [&'a Path]) -> Self {
        cache.remove_paths(paths);
        Self { cache, paths }
    }
}

impl Drop for PathInvalidation<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let removed = self
                .cache
                .state
                .lock()
                .ok()
                .map(|mut state| state.remove_paths(self.paths));
            drop(removed);
        } else {
            self.cache.remove_paths(self.paths);
        }
    }
}

#[derive(Debug)]
struct CachedFile {
    file: OpenFile,
    last_used: Instant,
}

impl CachedFile {
    fn is_idle(&self, now: Instant, idle_timeout: Duration) -> bool {
        now.saturating_duration_since(self.last_used) >= idle_timeout
    }
}

#[derive(Debug, Default)]
struct CacheState {
    entries: HashMap<FileHandleU64, CachedFile>,
    generation: u64,
}

impl CacheState {
    fn remove_paths(&mut self, paths: &[&Path]) -> Vec<CachedFile> {
        self.generation = self.generation.wrapping_add(1);
        self.entries
            .extract_if(|_, entry| paths.iter().any(|path| entry.file.path().starts_with(path)))
            .map(|(_, entry)| entry)
            .collect()
    }

    fn take_expired(&mut self, now: Instant, idle_timeout: Duration) -> Vec<CachedFile> {
        self.entries
            .extract_if(|_, entry| entry.is_idle(now, idle_timeout))
            .map(|(_, entry)| entry)
            .collect()
    }
}

/// Bounded cache of read-only descriptors with an idle timeout refreshed on reads.
///
/// Evicted files are dropped outside the mutex so closing an OS descriptor
/// cannot block unrelated cache operations.
#[derive(Debug)]
pub(super) struct FileCache {
    idle_timeout: Duration,
    max_capacity: NonZeroUsize,
    state: Arc<Mutex<CacheState>>,
}

impl FileCache {
    /// Creates the cache and starts its idle-descriptor reaper.
    ///
    /// # Panics
    ///
    /// Panics outside a Tokio runtime because the cache spawns an expiry task.
    pub(super) fn new() -> Self {
        Self::with_limits(DEFAULT_IDLE_TIMEOUT, DEFAULT_MAX_CAPACITY)
    }

    fn with_limits(idle_timeout: Duration, max_capacity: NonZeroUsize) -> Self {
        let state = Arc::new(Mutex::new(CacheState::default()));
        let weak = Arc::downgrade(&state);
        let interval = (idle_timeout / 2).max(Duration::from_millis(1));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(state) = weak.upgrade() else { break };
                let expired = {
                    let mut state = state.lock().expect("lock is poisoned");
                    let now = Instant::now();
                    state.take_expired(now, idle_timeout)
                };
                drop(expired);
            }
        });
        Self {
            idle_timeout,
            max_capacity,
            state,
        }
    }

    /// Returns a cached descriptor and refreshes its last use, or returns a slot.
    /// Idle entries remain available until a cleanup or eviction removes them.
    pub(super) fn lookup(&self, handle: FileHandleU64) -> Lookup<'_> {
        let mut state = self.state.lock().expect("lock is poisoned");
        if let Some(entry) = state.entries.get_mut(&handle) {
            entry.last_used = Instant::now();
            return Lookup::Hit(entry.file.clone());
        }
        Lookup::Miss(VacantEntry {
            cache: self,
            handle,
            generation: state.generation,
        })
    }

    fn bump_and_remove(&self, handle: FileHandleU64) -> u64 {
        let (removed, generation) = {
            let mut state = self.state.lock().expect("lock is poisoned");
            state.generation = state.generation.wrapping_add(1);
            (state.entries.remove(&handle), state.generation)
        };
        drop(removed);
        generation
    }

    /// Evicts a stale descriptor and reserves a slot at the new generation.
    pub(super) fn evict_for_reopen(&self, handle: FileHandleU64) -> VacantEntry<'_> {
        VacantEntry {
            cache: self,
            handle,
            generation: self.bump_and_remove(handle),
        }
    }

    /// Evicts a handle and invalidates insertion slots issued before this call.
    pub(super) fn remove(&self, handle: FileHandleU64) {
        let _ = self.bump_and_remove(handle);
    }

    /// Releases cache-owned descriptors at or below `paths` before polling `op`
    /// so they do not block Windows deletes or renames. On completion or
    /// cancellation, evicts descriptors cached by racing reads and invalidates
    /// outstanding insertion slots.
    pub(super) async fn with_invalidated_paths<T>(
        &self,
        paths: &[&Path],
        op: impl Future<Output = T>,
    ) -> T {
        let _guard = PathInvalidation::new(self, paths);
        op.await
    }

    fn remove_paths(&self, paths: &[&Path]) {
        let removed = {
            let mut state = self.state.lock().expect("lock is poisoned");
            state.remove_paths(paths)
        };
        drop(removed);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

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
        first_open.insert(file.clone());
        miss(&cache, second).insert(other.clone());
        racing_open.insert(other.clone());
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
        assert!(other.ptr_eq(&found));
        drop(found);

        miss(&cache, third).insert(other);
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
        miss(&cache, idle).insert(file.clone());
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
        let cache = FileCache::new();
        let id = FileHandleU64::new(2);
        miss(&cache, id).insert(file.clone());
        let previous_use = {
            let mut state = cache.state.lock().unwrap();
            let original_use = Instant::now().checked_sub(DEFAULT_IDLE_TIMEOUT).unwrap();
            state.entries.get_mut(&id).unwrap().last_used = original_use;
            original_use
        };

        assert!(matches!(cache.lookup(id), Lookup::Hit(_)));
        let after_hit = Instant::now();
        let expired = {
            let mut state = cache.state.lock().unwrap();
            assert!(state.entries[&id].last_used > previous_use);
            state.take_expired(after_hit, DEFAULT_IDLE_TIMEOUT)
        };
        assert!(expired.is_empty());
        let expired = {
            let mut state = cache.state.lock().unwrap();
            state.take_expired(after_hit + DEFAULT_IDLE_TIMEOUT, DEFAULT_IDLE_TIMEOUT)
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
        cache.remove(id);
        entry.insert(file.clone());

        let entry = miss(&cache, id);
        let paths = [file.path()];
        let racing_entry = cache
            .with_invalidated_paths(&paths, async {
                entry.insert(file.clone());
                let racing_entry = miss(&cache, id);
                miss(&cache, id).insert(file.clone());
                assert!(matches!(cache.lookup(id), Lookup::Hit(_)));
                racing_entry
            })
            .await;
        assert_eq!(file.strong_count(), 1);
        racing_entry.insert(file);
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
                miss(&cache, id).insert(file.clone());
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
            files.push(file.clone());
            miss(&cache, handle).insert(file);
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
}
