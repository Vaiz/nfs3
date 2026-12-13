mod entry;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) use entry::{HitRead, HitWrite, Lookup, OccupiedEntry, VacantEntry};
use nfs3_server::vfs::FileHandleU64;

use super::namespace_lock::{NamespaceLock, NamespaceWriteProof};
use super::open_file::OpenFile;

const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_MAX_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();

/// Whether a successful rename changed the filesystem.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RenameOutcome {
    Renamed,
    NoOp,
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

#[must_use]
struct PublishedFile {
    sync_failed: bool,
    expired: Vec<CachedFile>,
    evicted: Option<CachedFile>,
    replaced: Option<CachedFile>,
}

pub(super) enum PublishOutcome {
    Clean,
    SyncFailed,
    NotCached,
}

#[derive(Debug, Default)]
struct FailedSyncs {
    entries: HashSet<PathBuf>,
}

impl FailedSyncs {
    fn contains(&self, path: &Path) -> bool {
        !self.entries.is_empty() && self.entries.contains(path)
    }

    fn record(&mut self, file: &OpenFile) {
        if file.has_sync_failed() && !self.contains(file.path()) {
            self.entries.insert(file.path().to_path_buf());
        }
    }

    fn clear(&mut self, path: &Path) {
        self.entries.retain(|entry| !entry.starts_with(path));
    }

    fn relocate(&mut self, from: &Path, to: &Path) {
        let moved: Vec<_> = self
            .entries
            .extract_if(|path| path.starts_with(from))
            .map(|path| {
                let suffix = path.strip_prefix(from).expect("path matched source prefix");
                if suffix.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(suffix)
                }
            })
            .collect();
        self.entries.extend(moved);
    }
}

#[derive(Debug, Default)]
struct CacheState {
    entries: HashMap<FileHandleU64, CachedFile>,
    failed_syncs: FailedSyncs,
    generation: u64,
}

impl CacheState {
    fn descriptor_sync_failed(&self, file: &OpenFile) -> bool {
        self.failed_syncs.contains(file.path()) || file.has_sync_failed()
    }

    fn remove_entry(&mut self, handle: FileHandleU64) -> Option<CachedFile> {
        let entry = self.entries.remove(&handle)?;
        self.failed_syncs.record(&entry.file);
        Some(entry)
    }

    fn extract_entries(&mut self, mut matches: impl FnMut(&CachedFile) -> bool) -> Vec<CachedFile> {
        self.entries
            .extract_if(|_, entry| matches(entry))
            .map(|(_, entry)| {
                self.failed_syncs.record(&entry.file);
                entry
            })
            .collect()
    }

    fn remove_paths(&mut self, paths: &[PathBuf]) -> Vec<CachedFile> {
        self.generation = self.generation.wrapping_add(1);
        self.extract_entries(|entry| paths.iter().any(|path| entry.file.path().starts_with(path)))
    }

    fn take_expired(&mut self, now: Instant, idle_timeout: Duration) -> Vec<CachedFile> {
        self.extract_entries(|entry| entry.is_idle(now, idle_timeout))
    }

    fn publish(
        &mut self,
        handle: FileHandleU64,
        generation: u64,
        file: &OpenFile,
        max_capacity: NonZeroUsize,
        idle_timeout: Duration,
    ) -> Option<PublishedFile> {
        if self.generation != generation
            || self
                .entries
                .get(&handle)
                .is_some_and(|entry| entry.file.is_writable())
        {
            return None;
        }

        let now = Instant::now();
        let mut expired = Vec::new();
        let mut evicted = None;
        if !self.entries.contains_key(&handle) && self.entries.len() >= max_capacity.get() {
            expired = self.take_expired(now, idle_timeout);
            if self.entries.len() >= max_capacity.get()
                && let Some(least_recent) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(handle, _)| *handle)
            {
                evicted = self.remove_entry(least_recent);
            }
        }
        let replaced = self.remove_entry(handle);
        self.entries.insert(
            handle,
            CachedFile {
                file: file.clone(),
                last_used: now,
            },
        );
        Some(PublishedFile {
            sync_failed: self.descriptor_sync_failed(file),
            expired,
            evicted,
            replaced,
        })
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
    shared: Arc<Shared>,
    namespace_lock: NamespaceLock,
}

impl FileCache {
    /// Creates the cache and starts its idle-descriptor reaper.
    ///
    /// # Panics
    ///
    /// Panics outside a Tokio runtime because the cache spawns an expiry task.
    pub(super) fn new(namespace_lock: NamespaceLock) -> Self {
        Self::with_limits(DEFAULT_IDLE_TIMEOUT, DEFAULT_MAX_CAPACITY, namespace_lock)
    }

    fn with_limits(
        idle_timeout: Duration,
        max_capacity: NonZeroUsize,
        namespace_lock: NamespaceLock,
    ) -> Self {
        let shared = Arc::new(Shared {
            idle_timeout,
            max_capacity,
            state: Mutex::new(CacheState::default()),
        });
        let weak = Arc::downgrade(&shared);
        let reaper_lock = namespace_lock.clone();
        let interval = (idle_timeout / 2).max(Duration::from_millis(1));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(shared) = weak.upgrade() else { break };
                let _guard = reaper_lock.read().await;
                let expired = {
                    let mut state = shared.state.lock().expect("lock is poisoned");
                    let now = Instant::now();
                    state.take_expired(now, shared.idle_timeout)
                };
                drop(expired);
            }
        });
        Self {
            shared,
            namespace_lock,
        }
    }

    /// Returns a cached descriptor and refreshes its last use, or returns a slot.
    /// Idle entries remain available until a cleanup or eviction removes them.
    pub(super) async fn lookup(&self, handle: FileHandleU64) -> Lookup {
        self.lookup_with(handle, |_| true).await
    }

    /// Returns and refreshes a read-write hit, or returns a slot without
    /// disturbing an existing read-only entry.
    pub(super) async fn lookup_writable(&self, handle: FileHandleU64) -> Lookup {
        self.lookup_with(handle, OpenFile::is_writable).await
    }

    async fn lookup_with(
        &self,
        handle: FileHandleU64,
        accepts: impl FnOnce(&OpenFile) -> bool,
    ) -> Lookup {
        let guard = self.namespace_lock.read().await;
        let mut state = self.shared.state.lock().expect("lock is poisoned");
        let shared = Arc::clone(&self.shared);
        if let Some(entry) = state.entries.get_mut(&handle)
            && accepts(&entry.file)
        {
            entry.last_used = Instant::now();
            let file = entry.file.clone();
            return Lookup::Hit(OccupiedEntry {
                shared,
                handle,
                sync_failed: state.descriptor_sync_failed(&file),
                file,
                guard,
            });
        }
        Lookup::Miss(VacantEntry {
            shared,
            handle,
            generation: state.generation,
            guard,
        })
    }

    /// Evicts descriptors before running `op` exclusively, preserving failures.
    pub(super) async fn with_invalidated_path<T, E, Fut>(
        &self,
        path: PathBuf,
        op: impl FnOnce(PathBuf, NamespaceWriteProof) -> Fut + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        self.mutate([path], |[path], proof| op(path, proof), |_, _, _| {})
            .await
    }

    /// Invalidates descriptors around a path replacement or removal.
    /// On success, clears recorded failures at and below the replaced path.
    pub(super) async fn with_replaced_path<T, E, Fut>(
        &self,
        path: PathBuf,
        op: impl FnOnce(PathBuf, NamespaceWriteProof) -> Fut + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        self.mutate(
            [path],
            |[path], proof| op(path, proof),
            |failures, [path], _| failures.clear(path),
        )
        .await
    }

    /// Invalidates both rename subtrees. On success, pre-existing failures
    /// follow the source, and pre-existing destination failures are cleared.
    pub(super) async fn with_renamed_paths<E, Fut>(
        &self,
        from: PathBuf,
        to: PathBuf,
        op: impl FnOnce(PathBuf, PathBuf, NamespaceWriteProof) -> Fut + Send + 'static,
    ) -> Result<(), E>
    where
        E: Send + 'static,
        Fut: Future<Output = Result<RenameOutcome, E>> + Send,
    {
        self.mutate(
            [from, to],
            |[from, to], proof| op(from, to, proof),
            |failures, [from, to], outcome| {
                if *outcome == RenameOutcome::Renamed && from != to {
                    failures.clear(to);
                    failures.relocate(from, to);
                }
            },
        )
        .await
        .map(|_| ())
    }

    async fn mutate<const N: usize, T, E, Fut>(
        &self,
        paths: [PathBuf; N],
        op: impl FnOnce([PathBuf; N], NamespaceWriteProof) -> Fut + Send + 'static,
        on_success: impl FnOnce(&mut FailedSyncs, &[PathBuf; N], &T) + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        let guard = self.namespace_lock.write().await;
        let shared = Arc::clone(&self.shared);
        // Keep the gate through bookkeeping even if the request is cancelled.
        tokio::spawn(async move {
            let removed = shared
                .state
                .lock()
                .expect("lock is poisoned")
                .remove_paths(&paths);
            drop(removed);
            let result = op(paths.clone(), guard.proof()).await;
            if let Ok(value) = &result {
                let mut state = shared.state.lock().expect("lock is poisoned");
                on_success(&mut state.failed_syncs, &paths, value);
            }
            drop(guard);
            result
        })
        .await
        .expect("mutation task panicked")
    }
}

#[derive(Debug)]
pub(super) struct Shared {
    idle_timeout: Duration,
    max_capacity: NonZeroUsize,
    state: Mutex<CacheState>,
}

impl Shared {
    fn publish(&self, handle: FileHandleU64, generation: u64, file: &OpenFile) -> PublishOutcome {
        if !file.is_cacheable() {
            return PublishOutcome::NotCached;
        }
        let published = self.state.lock().expect("lock is poisoned").publish(
            handle,
            generation,
            file,
            self.max_capacity,
            self.idle_timeout,
        );
        let Some(PublishedFile {
            sync_failed,
            expired,
            evicted,
            replaced,
        }) = published
        else {
            return PublishOutcome::NotCached;
        };
        drop((expired, evicted, replaced));
        if sync_failed {
            PublishOutcome::SyncFailed
        } else {
            PublishOutcome::Clean
        }
    }

    fn has_sync_failed(&self, handle: FileHandleU64, path: &Path) -> bool {
        let state = self.state.lock().expect("lock is poisoned");
        state.failed_syncs.contains(path)
            || state
                .entries
                .get(&handle)
                .is_some_and(|entry| entry.file.has_sync_failed())
    }

    fn retire(&self, handle: FileHandleU64, file: &OpenFile) -> u64 {
        let (removed, generation) = {
            let mut state = self.state.lock().expect("lock is poisoned");
            let removed = if state
                .entries
                .get(&handle)
                .is_some_and(|entry| entry.file.ptr_eq(file))
            {
                state.generation = state.generation.wrapping_add(1);
                state.remove_entry(handle)
            } else {
                state.failed_syncs.record(file);
                None
            };
            (removed, state.generation)
        };
        drop(removed);
        generation
    }

    fn sync_and_record(
        &self,
        handle: FileHandleU64,
        file: &OpenFile,
        run: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        match run() {
            Err(error) => {
                self.retire(handle, file);
                Err(error)
            }
            Ok(()) if self.has_sync_failed(handle, file.path()) => {
                Err(io::Error::other("writeback sync failed"))
            }
            Ok(()) => Ok(()),
        }
    }
}
