use std::fs::Metadata;
use std::io;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use nfs3_server::vfs::FileHandleU64;
use tokio::sync::OwnedRwLockReadGuard;

use super::super::open_file::{FileOpen, ReadChunk, ReadOutcome, WriteOutcome, WriteSync};
use super::{CacheState, FileCache, OpenFile};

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

    /// Records the descriptor's sync failure, if any, and evicts it if still cached.
    /// The reopen slot captures the generation after any eviction.
    #[cfg(test)]
    pub(super) fn evict_for_reopen(self) -> VacantEntry<'a> {
        VacantEntry {
            cache: self.cache,
            handle: self.handle,
            generation: FileCache::retire_in(&self.cache.state, self.handle, &self.file),
            guard: self.guard,
        }
    }

    /// Records the descriptor's sync failure, if any, and evicts it if still cached.
    #[cfg(test)]
    pub(super) fn remove(self) {
        FileCache::retire_in(&self.cache.state, self.handle, &self.file);
    }

    /// Reads through a validated descriptor; a stale hit retains the I/O gate.
    pub(in crate::mirror) async fn read_if_same(
        self,
        offset: u64,
        count: u32,
    ) -> io::Result<HitRead<'a>> {
        let Self {
            cache,
            handle,
            file,
            guard,
            ..
        } = self;
        let work = GatedFile {
            file,
            state: Arc::clone(&cache.state),
            guard,
        };
        let outcome = tokio::task::spawn_blocking(move || {
            let work = work;
            match work.file.read_if_same_blocking(offset, count) {
                Ok(ReadOutcome::Read(chunk)) => Ok(ControlFlow::Continue(chunk)),
                Ok(ReadOutcome::Stale) => Ok(ControlFlow::Break(work.retire_for_reopen(handle))),
                Err(error) => {
                    FileCache::retire_in(&work.state, handle, &work.file);
                    Err(error)
                }
            }
        })
        .await
        .expect("read task panicked")?;
        match outcome {
            ControlFlow::Continue(chunk) => Ok(HitRead::Read(chunk)),
            ControlFlow::Break((generation, guard)) => Ok(HitRead::Stale(VacantEntry {
                cache,
                handle,
                generation,
                guard,
            })),
        }
    }

    /// Writes through a validated descriptor; a stale hit retains the I/O gate.
    pub(in crate::mirror) async fn write_if_same(
        self,
        offset: u64,
        data: &Bytes,
        requested: WriteSync,
    ) -> io::Result<HitWrite<'a>> {
        let Self {
            cache,
            handle,
            file,
            sync_failed,
            guard,
        } = self;
        let sync = if sync_failed {
            WriteSync::Durable
        } else {
            requested
        };
        let data = data.clone();
        let work = GatedFile {
            file,
            state: Arc::clone(&cache.state),
            guard,
        };
        let outcome = tokio::task::spawn_blocking(move || {
            let work = work;
            match work.file.write_if_same_blocking(offset, &data, sync) {
                Ok(WriteOutcome::Written(metadata)) => Ok(ControlFlow::Continue(metadata)),
                Ok(WriteOutcome::Stale) => Ok(ControlFlow::Break(work.retire_for_reopen(handle))),
                Err(error) => {
                    FileCache::retire_in(&work.state, handle, &work.file);
                    Err(error)
                }
            }
        })
        .await
        .expect("write task panicked")?;
        match outcome {
            ControlFlow::Continue(metadata) => {
                Ok(HitWrite::Written(WrittenFile { metadata, sync }))
            }
            ControlFlow::Break((generation, guard)) => Ok(HitWrite::Stale(VacantEntry {
                cache,
                handle,
                generation,
                guard,
            })),
        }
    }

    /// Flushes this descriptor and records failure even if the request is dropped.
    pub(in crate::mirror) async fn sync_all(self) -> io::Result<()> {
        if self.sync_failed {
            return Err(io::Error::other("writeback sync failed"));
        }
        let Self {
            cache,
            handle,
            file,
            guard,
            ..
        } = self;
        let work = GatedFile {
            file: file.begin_sync(),
            state: Arc::clone(&cache.state),
            guard,
        };
        tokio::task::spawn_blocking(move || {
            let work = work;
            finish_sync(&work.state, handle, work.file.file(), work.file.run())
        })
        .await
        .expect("sync task panicked")
    }
}

// Move this as a whole into the worker so the descriptor drops before the
// gate, even if the closure never runs or panics.
struct GatedFile<T> {
    file: T,
    state: Arc<Mutex<CacheState>>,
    guard: OwnedRwLockReadGuard<()>,
}

impl GatedFile<OpenFile> {
    fn retire_for_reopen(self, handle: FileHandleU64) -> (u64, OwnedRwLockReadGuard<()>) {
        let generation = FileCache::retire_in(&self.state, handle, &self.file);
        drop(self.file);
        (generation, self.guard)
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

#[cfg(test)]
impl<'a> VacantEntry<'a> {
    /// Caches an eligible file and returns a hit bound to it, unless invalidation
    /// changed the generation or the handle already has a writable descriptor.
    /// A read-only descriptor can still be upgraded.
    pub(super) fn insert(self, file: &OpenFile) -> Option<OccupiedEntry<'a>> {
        let sync_failed = FileCache::publish_in(
            &self.cache.state,
            self.handle,
            self.generation,
            file,
            self.cache.max_capacity,
            self.cache.idle_timeout,
        )?;
        Some(OccupiedEntry {
            cache: self.cache,
            handle: self.handle,
            file: file.clone(),
            sync_failed,
            guard: self.guard,
        })
    }
}

impl VacantEntry<'_> {
    /// Opens and reads the file, caching its descriptor only after a successful read.
    pub(in crate::mirror) async fn open_and_read(
        self,
        path: PathBuf,
        offset: u64,
        count: u32,
    ) -> io::Result<FileOpen<ReadChunk>> {
        let Self {
            cache,
            handle,
            generation,
            guard,
        } = self;
        let state = Arc::clone(&cache.state);
        let max_capacity = cache.max_capacity;
        let idle_timeout = cache.idle_timeout;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let state = state;
            let FileOpen::Opened(opened) = OpenFile::open_and_read_blocking(path, offset, count)?
            else {
                return Ok(FileOpen::NotRegularFile);
            };
            FileCache::publish_in(
                &state,
                handle,
                generation,
                &opened.file,
                max_capacity,
                idle_timeout,
            );
            Ok(FileOpen::Opened(opened.chunk))
        })
        .await
        .expect("open and read task panicked")
    }

    /// Publishes the descriptor before writing; uncached or failed paths sync immediately.
    pub(in crate::mirror) async fn open_and_write(
        self,
        path: PathBuf,
        offset: u64,
        data: Bytes,
        requested: WriteSync,
    ) -> io::Result<FileOpen<WrittenFile>> {
        let Self {
            cache,
            handle,
            generation,
            guard,
        } = self;
        let state = Arc::clone(&cache.state);
        let max_capacity = cache.max_capacity;
        let idle_timeout = cache.idle_timeout;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let state = state;
            let FileOpen::Opened(file) = OpenFile::open_write_blocking(path)? else {
                return Ok(FileOpen::NotRegularFile);
            };
            let sync = match FileCache::publish_in(
                &state,
                handle,
                generation,
                &file,
                max_capacity,
                idle_timeout,
            ) {
                Some(false) => requested,
                _ => WriteSync::Durable,
            };
            match file.write_blocking(offset, &data, sync) {
                Ok(metadata) => Ok(FileOpen::Opened(WrittenFile { metadata, sync })),
                Err(error) => {
                    FileCache::retire_in(&state, handle, &file);
                    Err(error)
                }
            }
        })
        .await
        .expect("open and write task panicked")
    }

    /// Flushes a freshly opened descriptor without caching it.
    pub(in crate::mirror) async fn open_and_sync(self, path: PathBuf) -> io::Result<FileOpen<()>> {
        let Self {
            cache,
            handle,
            guard,
            ..
        } = self;
        if FileCache::has_sync_failed_in(&cache.state, handle, &path) {
            return Err(io::Error::other("writeback sync failed"));
        }
        let state = Arc::clone(&cache.state);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let state = state;
            let FileOpen::Opened(file) = OpenFile::open_write_blocking(path)? else {
                return Ok(FileOpen::NotRegularFile);
            };
            finish_sync(&state, handle, &file, file.sync_all_blocking())?;
            Ok(FileOpen::Opened(()))
        })
        .await
        .expect("open and sync task panicked")
    }
}

fn finish_sync(
    state: &Mutex<CacheState>,
    handle: FileHandleU64,
    file: &OpenFile,
    result: io::Result<()>,
) -> io::Result<()> {
    match result {
        Err(error) => {
            FileCache::retire_in(state, handle, file);
            Err(error)
        }
        Ok(()) if FileCache::has_sync_failed_in(state, handle, file.path()) => {
            Err(io::Error::other("writeback sync failed"))
        }
        Ok(()) => Ok(()),
    }
}
