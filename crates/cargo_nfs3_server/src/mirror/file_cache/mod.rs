mod entry;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) use entry::{Lookup, OccupiedEntry, VacantEntry};
use nfs3_server::vfs::FileHandleU64;

use super::OpenFile;

const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_MAX_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();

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

/// Bounded cache of read-only and read-write descriptors with an idle timeout
/// refreshed on hits. Writes can upgrade a read-only entry without evicting it
/// if opening for write fails.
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
        self.lookup_with(handle, |_| true)
    }

    /// Returns and refreshes a read-write hit, or returns a slot without
    /// disturbing an existing read-only entry.
    pub(super) fn lookup_writable(&self, handle: FileHandleU64) -> Lookup<'_> {
        self.lookup_with(handle, OpenFile::is_writable)
    }

    fn lookup_with(
        &self,
        handle: FileHandleU64,
        accepts: impl FnOnce(&OpenFile) -> bool,
    ) -> Lookup<'_> {
        let mut state = self.state.lock().expect("lock is poisoned");
        if let Some(entry) = state.entries.get_mut(&handle)
            && accepts(&entry.file)
        {
            entry.last_used = Instant::now();
            return Lookup::Hit(OccupiedEntry {
                cache: self,
                handle,
                file: entry.file.clone(),
            });
        }
        Lookup::Miss(VacantEntry {
            cache: self,
            handle,
            generation: state.generation,
        })
    }

    /// Releases cache-owned descriptors at or below `paths` before polling `op`
    /// so they do not block Windows deletes or renames. On completion or
    /// cancellation, evicts descriptors cached by racing reads or writes and
    /// invalidates outstanding insertion slots.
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
