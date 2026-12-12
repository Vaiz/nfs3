use std::fs::Metadata;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytes::Bytes;
use nfs3_server::vfs::FileHandleU64;
use tokio::sync::OwnedRwLockReadGuard;

use super::super::open_file::{ReadChunk, ReadOutcome, WriteOutcome, WriteSync};
use super::{CacheState, CachedFile, FileCache, OpenFile};

/// A completed cached read or a slot to reopen a stale descriptor.
pub(in crate::mirror) enum HitRead<'a> {
    Read(ReadChunk),
    Stale(VacantEntry<'a>),
}

/// A completed cached write or a slot to reopen a stale descriptor.
pub(in crate::mirror) enum HitWrite<'a> {
    Written(WrittenFile),
    Stale(VacantEntry<'a>),
}

/// Metadata and the durability actually used by a write.
pub(in crate::mirror) struct WrittenFile {
    pub(in crate::mirror) metadata: Metadata,
    pub(in crate::mirror) sync: WriteSync,
}

/// A reusable open file or an opportunity to cache a newly opened one.
#[derive(Debug)]
pub(in crate::mirror) enum Lookup<'a> {
    Hit(OccupiedEntry<'a>),
    Miss(VacantEntry<'a>),
}

/// A cache hit bound to the exact descriptor that was looked up.
#[derive(Debug)]
pub(in crate::mirror) struct OccupiedEntry<'a> {
    pub(super) cache: &'a FileCache,
    pub(super) handle: FileHandleU64,
    pub(super) file: OpenFile,
    pub(super) sync_failed: bool,
    pub(super) guard: OwnedRwLockReadGuard<()>,
}

impl<'a> OccupiedEntry<'a> {
    /// Borrows the descriptor associated with this hit.
    #[cfg(test)]
    pub(in crate::mirror) const fn file(&self) -> &OpenFile {
        &self.file
    }

    /// Reports whether a sync failure was known when this entry was obtained.
    pub(in crate::mirror) const fn has_sync_failed(&self) -> bool {
        self.sync_failed
    }

    /// Records the descriptor's sync failure, if any, and evicts it if still cached.
    /// The reopen slot captures the generation after any eviction.
    pub(super) fn evict_for_reopen(self) -> VacantEntry<'a> {
        VacantEntry {
            cache: self.cache,
            handle: self.handle,
            generation: FileCache::retire_in(&self.cache.state, self.handle, &self.file),
            guard: self.guard,
        }
    }

    /// Records the descriptor's sync failure, if any, and evicts it if still cached.
    pub(super) fn remove(self) {
        FileCache::retire_in(&self.cache.state, self.handle, &self.file);
    }

    /// Reads through a validated descriptor; a stale hit retains the I/O gate.
    pub(in crate::mirror) async fn read_if_same(
        self,
        offset: u64,
        count: u32,
    ) -> io::Result<HitRead<'a>> {
        match self.file.read_if_same(offset, count).await {
            Ok(ReadOutcome::Read(chunk)) => Ok(HitRead::Read(chunk)),
            Ok(ReadOutcome::Stale) => Ok(HitRead::Stale(self.evict_for_reopen())),
            Err(error) => {
                self.remove();
                Err(error)
            }
        }
    }

    /// Writes through a validated descriptor; a stale hit retains the I/O gate.
    pub(in crate::mirror) async fn write_if_same(
        self,
        offset: u64,
        data: &Bytes,
        requested: WriteSync,
    ) -> io::Result<HitWrite<'a>> {
        let sync = if self.has_sync_failed() {
            WriteSync::Durable
        } else {
            requested
        };
        let entry = if sync == WriteSync::Durable {
            let Self {
                cache,
                handle,
                file,
                sync_failed,
                guard,
            } = self;
            let state = Arc::clone(&cache.state);
            let data = data.clone();
            let (file, guard, result) = tokio::spawn(async move {
                let result = file.write_if_same(offset, &data, sync).await;
                if result.is_err() {
                    FileCache::retire_in(&state, handle, &file);
                }
                (file, guard, result)
            })
            .await
            .expect("write task panicked");
            let outcome = result?;
            return match outcome {
                WriteOutcome::Written(metadata) => {
                    Ok(HitWrite::Written(WrittenFile { metadata, sync }))
                }
                WriteOutcome::Stale => Ok(HitWrite::Stale(
                    Self {
                        cache,
                        handle,
                        file,
                        sync_failed,
                        guard,
                    }
                    .evict_for_reopen(),
                )),
            };
        } else {
            self.file.write_if_same(offset, data, sync).await
        };
        match entry {
            Ok(WriteOutcome::Written(metadata)) => {
                Ok(HitWrite::Written(WrittenFile { metadata, sync }))
            }
            Ok(WriteOutcome::Stale) => Ok(HitWrite::Stale(self.evict_for_reopen())),
            Err(error) => {
                self.remove();
                Err(error)
            }
        }
    }

    /// Flushes this descriptor and records failure even if the request is dropped.
    pub(in crate::mirror) async fn sync_all(self) -> io::Result<()> {
        sync_file(
            Arc::clone(&self.cache.state),
            self.guard,
            self.handle,
            self.file,
        )
        .await
    }
}

/// Single-use insertion slot for a handle at the generation observed on a miss.
#[derive(Debug)]
#[must_use]
pub(in crate::mirror) struct VacantEntry<'a> {
    pub(super) cache: &'a FileCache,
    pub(super) handle: FileHandleU64,
    pub(super) generation: u64,
    pub(super) guard: OwnedRwLockReadGuard<()>,
}

impl<'a> VacantEntry<'a> {
    /// Caches an eligible file and returns a hit bound to it, unless invalidation
    /// changed the generation or the handle already has a writable descriptor.
    /// A read-only descriptor can still be upgraded.
    pub(in crate::mirror) fn insert(self, file: &OpenFile) -> Option<OccupiedEntry<'a>> {
        let sync_failed = self.cache_file(file)?;
        Some(OccupiedEntry {
            cache: self.cache,
            handle: self.handle,
            file: file.clone(),
            sync_failed,
            guard: self.guard,
        })
    }

    fn cache_file(&self, file: &OpenFile) -> Option<bool> {
        if !file.is_cacheable() {
            return None;
        }
        let capacity = self.cache.max_capacity.get();
        let idle_timeout = self.cache.idle_timeout;
        let mut expired = Vec::new();
        let (evicted, replaced, sync_failed) = {
            let mut state = self.cache.state.lock().expect("lock is poisoned");
            if state.generation != self.generation
                || state
                    .entries
                    .get(&self.handle)
                    .is_some_and(|entry| entry.file.is_writable())
            {
                return None;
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
                    evicted = state.remove_entry(least_recent);
                }
            }
            let replaced = state.remove_entry(self.handle);
            state.entries.insert(
                self.handle,
                CachedFile {
                    file: file.clone(),
                    last_used: now,
                },
            );
            (evicted, replaced, state.descriptor_sync_failed(file))
        };
        drop((expired, evicted, replaced));
        Some(sync_failed)
    }

    /// Checks for a recorded failure before opening the path for commit.
    pub(in crate::mirror) fn has_sync_failed(&self, path: &Path) -> bool {
        FileCache::has_sync_failed_in(&self.cache.state, self.handle, path)
    }

    /// Publishes the descriptor before writing; uncached or failed paths sync immediately.
    pub(in crate::mirror) async fn insert_and_write(
        self,
        file: OpenFile,
        offset: u64,
        data: Bytes,
        requested: WriteSync,
    ) -> io::Result<WrittenFile> {
        let sync = match self.cache_file(&file) {
            Some(false) => requested,
            _ => WriteSync::Durable,
        };
        let Self {
            cache,
            handle,
            guard,
            ..
        } = self;
        let metadata = if sync == WriteSync::Deferred {
            let result = write_file(&cache.state, handle, &file, offset, &data, sync).await;
            drop(file);
            drop(guard);
            result?
        } else {
            let state = Arc::clone(&cache.state);
            tokio::spawn(async move {
                let result = write_file(&state, handle, &file, offset, &data, sync).await;
                drop(file);
                drop(guard);
                result
            })
            .await
            .expect("write task panicked")?
        };
        Ok(WrittenFile { metadata, sync })
    }

    /// Flushes a freshly opened descriptor without caching it.
    pub(in crate::mirror) async fn sync_all(self, file: OpenFile) -> io::Result<()> {
        sync_file(Arc::clone(&self.cache.state), self.guard, self.handle, file).await
    }
}

async fn write_file(
    state: &Mutex<CacheState>,
    handle: FileHandleU64,
    file: &OpenFile,
    offset: u64,
    data: &Bytes,
    sync: WriteSync,
) -> io::Result<Metadata> {
    let result = file.write(offset, data, sync).await;
    if result.is_err() {
        FileCache::retire_in(state, handle, file);
    }
    result
}

async fn sync_file(
    state: Arc<Mutex<CacheState>>,
    guard: OwnedRwLockReadGuard<()>,
    handle: FileHandleU64,
    file: OpenFile,
) -> io::Result<()> {
    tokio::spawn(async move {
        let result = match file.sync_all().await {
            Err(error) => {
                FileCache::retire_in(&state, handle, &file);
                Err(error)
            }
            Ok(()) if FileCache::has_sync_failed_in(&state, handle, file.path()) => {
                Err(io::Error::other("writeback sync failed"))
            }
            Ok(()) => Ok(()),
        };
        drop(file);
        drop(guard);
        result
    })
    .await
    .expect("sync task panicked")
}
