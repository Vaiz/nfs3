use std::fs::Metadata;
use std::io;
use std::sync::Arc;

use bytes::Bytes;
use nfs3_server::vfs::FileHandleU64;

use super::super::namespace_lock::NamespaceReadGuard;
use super::super::open_file::{
    FileOpen, OpenFile, PendingSync, ReadChunk, ReadOutcome, WriteOutcome, WriteSync,
};
use super::super::path_check::{PathCheckError, verify_parent_dir_blocking};
use super::super::symbols_cache::ResolvedPath;
use super::{PublishOutcome, Shared};

/// A completed cached read or a slot to reopen a stale descriptor.
pub(in crate::mirror) enum HitRead {
    Read(ReadChunk),
    Stale(VacantEntry),
}

/// A completed cached write or a slot to reopen a stale descriptor.
pub(in crate::mirror) enum HitWrite {
    Written(WrittenFile),
    Stale(VacantEntry),
}

/// Metadata and the durability actually used by a write.
pub(in crate::mirror) struct WrittenFile {
    pub(in crate::mirror) metadata: Metadata,
    pub(in crate::mirror) sync: WriteSync,
}

/// A reusable open file or an opportunity to cache a newly opened one.
#[derive(Debug)]
pub(in crate::mirror) enum Lookup {
    Hit(OccupiedEntry),
    Miss(VacantEntry),
}

/// A cache hit bound to the exact descriptor that was looked up.
#[derive(Debug)]
pub(in crate::mirror) struct OccupiedEntry {
    // The OS descriptor must drop before the mutation gate is released on Windows.
    pub(super) file: OpenFile,
    pub(super) shared: Arc<Shared>,
    pub(super) handle: FileHandleU64,
    pub(super) sync_failed: bool,
    pub(super) guard: NamespaceReadGuard,
}

impl OccupiedEntry {
    fn retire_for_reopen(self) -> VacantEntry {
        let generation = self.shared.retire(self.handle, &self.file);
        drop(self.file);
        VacantEntry {
            shared: self.shared,
            handle: self.handle,
            generation,
            guard: self.guard,
        }
    }

    /// Reads through a validated descriptor; a stale hit retains the I/O gate.
    pub(in crate::mirror) async fn read_if_same(
        self,
        offset: u64,
        count: u32,
    ) -> io::Result<HitRead> {
        tokio::task::spawn_blocking(move || {
            let entry = self;
            match entry.file.read_if_same_blocking(offset, count) {
                Ok(ReadOutcome::Read(chunk)) => Ok(HitRead::Read(chunk)),
                Ok(ReadOutcome::Stale) => Ok(HitRead::Stale(entry.retire_for_reopen())),
                Err(error) => {
                    entry.shared.retire(entry.handle, &entry.file);
                    Err(error)
                }
            }
        })
        .await
        .expect("read task panicked")
    }

    /// Writes through a validated descriptor; a stale hit retains the I/O gate.
    pub(in crate::mirror) async fn write_if_same(
        self,
        offset: u64,
        data: &Bytes,
        requested: WriteSync,
    ) -> io::Result<HitWrite> {
        let data = data.clone();
        tokio::task::spawn_blocking(move || {
            let entry = self;
            let sync = if entry.sync_failed {
                WriteSync::Durable
            } else {
                requested
            };
            match entry.file.write_if_same_blocking(offset, &data, sync) {
                Ok(WriteOutcome::Written(metadata)) => {
                    Ok(HitWrite::Written(WrittenFile { metadata, sync }))
                }
                Ok(WriteOutcome::Stale) => Ok(HitWrite::Stale(entry.retire_for_reopen())),
                Err(error) => {
                    entry.shared.retire(entry.handle, &entry.file);
                    Err(error)
                }
            }
        })
        .await
        .expect("write task panicked")
    }

    /// Flushes this descriptor and records failure even if the request is dropped.
    pub(in crate::mirror) async fn sync_all(self) -> io::Result<()> {
        if self.sync_failed {
            return Err(io::Error::other("writeback sync failed"));
        }
        let Self {
            shared,
            handle,
            file,
            guard,
            ..
        } = self;
        let work = PendingGatedSync {
            sync: file.begin_sync(),
            shared,
            guard,
        };
        tokio::task::spawn_blocking(move || {
            let work = work;
            let PendingGatedSync {
                guard: _guard,
                shared,
                sync,
            } = work;
            shared.sync_and_record(handle, sync.file(), || sync.run())
        })
        .await
        .expect("sync task panicked")
    }
}

struct PendingGatedSync {
    // The pending sync owns the descriptor and must drop before the gate on Windows.
    sync: PendingSync,
    shared: Arc<Shared>,
    guard: NamespaceReadGuard,
}

/// Single-use insertion slot for a handle at the generation observed on a miss.
#[derive(Debug)]
#[must_use]
pub(in crate::mirror) struct VacantEntry {
    pub(super) shared: Arc<Shared>,
    pub(super) handle: FileHandleU64,
    pub(super) generation: u64,
    pub(super) guard: NamespaceReadGuard,
}

impl VacantEntry {
    /// Verifies ancestors, opens and reads the file, caching its descriptor only after success.
    pub(in crate::mirror) async fn open_and_read(
        self,
        resolved: ResolvedPath,
        offset: u64,
        count: u32,
    ) -> Result<FileOpen<ReadChunk>, PathCheckError> {
        tokio::task::spawn_blocking(move || {
            let entry = self;
            // Bind the gate first so opened descriptors drop before it, even on unwind.
            let Self {
                guard: _guard,
                shared,
                handle,
                generation,
            } = entry;
            verify_parent_dir_blocking(resolved.ancestors_below_root())?;
            let FileOpen::Opened(opened) =
                OpenFile::open_and_read_blocking(resolved.into_path(), offset, count)?
            else {
                return Ok(FileOpen::NotRegularFile);
            };
            shared.publish(handle, generation, &opened.file);
            Ok(FileOpen::Opened(opened.chunk))
        })
        .await
        .expect("open and read task panicked")
    }

    /// Verifies ancestors and publishes the descriptor before writing; uncached or failed paths
    /// sync immediately.
    pub(in crate::mirror) async fn open_and_write(
        self,
        resolved: ResolvedPath,
        offset: u64,
        data: Bytes,
        requested: WriteSync,
    ) -> Result<FileOpen<WrittenFile>, PathCheckError> {
        tokio::task::spawn_blocking(move || {
            let entry = self;
            // Keep the gate alive until the opened descriptor has dropped.
            let Self {
                guard: _guard,
                shared,
                handle,
                generation,
            } = entry;
            verify_parent_dir_blocking(resolved.ancestors_below_root())?;
            let FileOpen::Opened(file) = OpenFile::open_write_blocking(resolved.into_path())?
            else {
                return Ok(FileOpen::NotRegularFile);
            };
            let sync = match shared.publish(handle, generation, &file) {
                PublishOutcome::Clean => requested,
                PublishOutcome::SyncFailed | PublishOutcome::NotCached => WriteSync::Durable,
            };
            match file.write_blocking(offset, &data, sync) {
                Ok(metadata) => Ok(FileOpen::Opened(WrittenFile { metadata, sync })),
                Err(error) => {
                    shared.retire(handle, &file);
                    Err(error.into())
                }
            }
        })
        .await
        .expect("open and write task panicked")
    }

    /// Verifies ancestors and flushes a freshly opened descriptor without caching it.
    pub(in crate::mirror) async fn open_and_sync(
        self,
        resolved: ResolvedPath,
    ) -> Result<FileOpen<()>, PathCheckError> {
        if self.shared.has_sync_failed(self.handle, resolved.path()) {
            return Err(io::Error::other("writeback sync failed").into());
        }
        tokio::task::spawn_blocking(move || {
            let entry = self;
            // The pending sync owns the descriptor and drops before the gate.
            let Self {
                guard: _guard,
                shared,
                handle,
                ..
            } = entry;
            verify_parent_dir_blocking(resolved.ancestors_below_root())?;
            let FileOpen::Opened(file) = OpenFile::open_write_blocking(resolved.into_path())?
            else {
                return Ok(FileOpen::NotRegularFile);
            };
            let sync = file.begin_sync();
            shared.sync_and_record(handle, sync.file(), || sync.run())?;
            Ok(FileOpen::Opened(()))
        })
        .await
        .expect("open and sync task panicked")
    }
}
