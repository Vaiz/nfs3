#[cfg(test)]
mod tests;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use bytes::Bytes;
#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

use self::platform::FileIdentity;

/// Bytes returned by one read and whether it reached the end of the file.
#[derive(Debug)]
pub(super) struct ReadChunk {
    pub(super) data: Bytes,
    pub(super) eof: bool,
}

/// Result of validating a cached descriptor before reading from it.
#[derive(Debug)]
pub(super) enum ReadOutcome {
    Read(ReadChunk),
    /// The file or its validation metadata changed; no bytes were read.
    Stale,
}

/// Result of opening a path for writing without accepting non-regular files.
#[derive(Debug)]
pub(super) enum WriteOpen {
    Opened(OpenFile),
    NotRegularFile,
}

/// Result of validating a cached descriptor before writing to it.
#[derive(Debug)]
pub(super) enum WriteOutcome {
    Written(Metadata),
    /// The descriptor cannot be reused; no bytes were written.
    Stale,
}

#[derive(Debug)]
enum Access {
    ReadOnly,
    ReadWrite,
    WriteOnly,
}

struct OpenedWriteFile {
    file: File,
    access: Access,
    metadata: Metadata,
}

struct WriteSnapshot {
    metadata: Metadata,
    seq: u64,
}

#[derive(Debug, Default)]
struct SyncState {
    synced_seq: u64,
    in_progress: bool,
}

#[derive(Debug)]
struct OpenFileInner {
    file: File,
    path: PathBuf,
    access: Access,
    cacheable: bool,
    identity: RwLock<FileIdentity>,
    write_seq: AtomicU64,
    sync_state: Mutex<SyncState>,
    sync_done: Condvar,
    sync_failed: AtomicBool,
}

/// Shared read-only or read-write descriptor, or an uncached write-only
/// descriptor, with metadata used to validate reuse.
///
/// Writes refresh the identity without accepting changes to the file or its
/// permissions. Durable writes can share a sync, but a failed sync makes the
/// descriptor ineligible for further writes.
#[derive(Debug, Clone)]
pub(super) struct OpenFile(Arc<OpenFileInner>);

impl OpenFile {
    /// Opens a path for reading, following symlinks but rejecting directories.
    /// Only regular files whose validation metadata matches before and after open are cacheable.
    pub(super) async fn open_read(path: PathBuf) -> io::Result<Self> {
        tokio::task::spawn_blocking(move || Self::open_read_blocking(path)).await?
    }

    fn open_read_blocking(path: PathBuf) -> io::Result<Self> {
        let link_meta = std::fs::symlink_metadata(&path)?;
        if link_meta.is_dir() {
            return Err(ErrorKind::IsADirectory.into());
        }
        let file = File::open(&path)?;
        let file_meta = file.metadata()?;
        if file_meta.is_dir() {
            return Err(ErrorKind::IsADirectory.into());
        }
        let identity = FileIdentity::from_metadata(&file_meta);
        let cacheable = link_meta.file_type().is_file()
            && file_meta.is_file()
            && FileIdentity::from_metadata(&link_meta) == identity;
        Ok(Self::new(file, path, Access::ReadOnly, cacheable, identity))
    }

    /// Opens a regular file for reading and writing, or for writing only if
    /// read access is denied. Write-only descriptors are not cacheable.
    pub(super) async fn open_write(path: PathBuf) -> io::Result<WriteOpen> {
        tokio::task::spawn_blocking(move || Self::open_write_blocking(path)).await?
    }

    fn open_write_blocking(path: PathBuf) -> io::Result<WriteOpen> {
        let link_meta = std::fs::symlink_metadata(&path)?;
        if !link_meta.file_type().is_file() {
            return Ok(WriteOpen::NotRegularFile);
        }
        let Some(opened) = platform::open_regular_write_file(&path, &link_meta)? else {
            return Ok(WriteOpen::NotRegularFile);
        };
        let file_identity = FileIdentity::from_metadata(&opened.metadata);
        let cacheable = FileIdentity::from_metadata(&link_meta) == file_identity;
        Ok(WriteOpen::Opened(Self::new(
            opened.file,
            path,
            opened.access,
            cacheable,
            file_identity,
        )))
    }

    fn new(
        file: File,
        path: PathBuf,
        access: Access,
        cacheable: bool,
        identity: FileIdentity,
    ) -> Self {
        let cacheable = matches!(access, Access::ReadOnly | Access::ReadWrite) && cacheable;
        Self(Arc::new(OpenFileInner {
            file,
            path,
            access,
            cacheable,
            identity: RwLock::new(identity),
            write_seq: AtomicU64::new(0),
            sync_state: Mutex::new(SyncState::default()),
            sync_done: Condvar::new(),
            sync_failed: AtomicBool::new(false),
        }))
    }

    /// Returns the original path used to open the descriptor.
    pub(super) fn path(&self) -> &Path {
        &self.0.path
    }

    /// Returns whether the descriptor is eligible for reuse by the cache.
    pub(super) fn is_cacheable(&self) -> bool {
        self.0.cacheable
    }

    /// Returns whether the descriptor was opened with write access.
    pub(super) fn is_writable(&self) -> bool {
        matches!(self.0.access, Access::ReadWrite | Access::WriteOnly)
    }

    /// Reads up to `count` bytes at `offset` without relying on a shared cursor.
    pub(super) async fn read(&self, offset: u64, count: u32) -> io::Result<ReadChunk> {
        let file = self.clone();
        tokio::task::spawn_blocking(move || file.read_blocking(offset, count)).await?
    }

    fn read_blocking(&self, offset: u64, count: u32) -> io::Result<ReadChunk> {
        self.read_with_len(self.0.file.metadata()?.len(), offset, count)
    }

    /// Reads only if both path and descriptor still match the recorded metadata.
    /// Unix checks device, inode, mode, owner, group, and status-change time.
    /// Windows uses a best-effort comparison without unsafe FFI.
    pub(super) async fn read_if_same(&self, offset: u64, count: u32) -> io::Result<ReadOutcome> {
        let file = self.clone();
        tokio::task::spawn_blocking(move || {
            let metadata = {
                let identity = file.0.identity.read().expect("lock is poisoned");
                file.metadata_if_same(&identity)?
            };
            let Some(metadata) = metadata else {
                return Ok(ReadOutcome::Stale);
            };
            file.read_with_len(metadata.len(), offset, count)
                .map(ReadOutcome::Read)
        })
        .await?
    }

    fn read_with_len(&self, len: u64, offset: u64, count: u32) -> io::Result<ReadChunk> {
        if offset >= len || count == 0 {
            return Ok(ReadChunk {
                data: Bytes::new(),
                eof: offset >= len,
            });
        }
        let to_read = count.min(u32::try_from(len - offset).unwrap_or(u32::MAX));
        let target_len = to_read as usize;
        let mut buf = vec![0; target_len];
        let total = read_exact_or_eof(&self.0.file, &mut buf, offset)?;
        buf.truncate(total);
        let eof = total < target_len || offset.saturating_add(total as u64) >= len;
        Ok(ReadChunk {
            data: Bytes::from(buf),
            eof,
        })
    }

    /// Writes at `offset`, refreshes the recorded metadata, and syncs to disk.
    pub(super) async fn write(&self, offset: u64, data: &Bytes) -> io::Result<Metadata> {
        let file = self.clone();
        let data = data.clone();
        tokio::task::spawn_blocking(move || {
            let snapshot = {
                let mut identity = file.0.identity.write().expect("lock is poisoned");
                if file.0.sync_failed.load(Ordering::Acquire) {
                    return Err(io::Error::other("cached file previously failed to sync"));
                }
                file.write_and_refresh(offset, &data, &mut identity)?
            };
            file.sync(snapshot.seq)?;
            Ok(snapshot.metadata)
        })
        .await?
    }

    /// Writes and syncs only if both path and descriptor match the recorded metadata.
    /// On Windows, metadata validation does not detect ACL-only changes.
    pub(super) async fn write_if_same(
        &self,
        offset: u64,
        data: &Bytes,
    ) -> io::Result<WriteOutcome> {
        let file = self.clone();
        let data = data.clone();
        tokio::task::spawn_blocking(move || {
            if file.0.sync_failed.load(Ordering::Acquire) {
                return Ok(WriteOutcome::Stale);
            }
            let snapshot = {
                let mut identity = file.0.identity.write().expect("lock is poisoned");
                if file.metadata_if_same(&identity)?.is_none()
                    || file.0.sync_failed.load(Ordering::Acquire)
                {
                    return Ok(WriteOutcome::Stale);
                }
                file.write_and_refresh(offset, &data, &mut identity)?
            };
            file.sync(snapshot.seq)?;
            Ok(WriteOutcome::Written(snapshot.metadata))
        })
        .await?
    }

    fn metadata_if_same(&self, identity: &FileIdentity) -> io::Result<Option<Metadata>> {
        let link_meta = std::fs::symlink_metadata(self.path())?;
        let file_meta = self.0.file.metadata()?;
        Ok((link_meta.file_type().is_file()
            && file_meta.is_file()
            && FileIdentity::from_metadata(&link_meta) == *identity
            && FileIdentity::from_metadata(&file_meta) == *identity)
            .then_some(file_meta))
    }

    fn write_and_refresh(
        &self,
        offset: u64,
        data: &[u8],
        identity: &mut FileIdentity,
    ) -> io::Result<WriteSnapshot> {
        platform::write_all_at(&self.0.file, data, offset)?;
        let metadata = self.0.file.metadata()?;
        let post_identity = FileIdentity::from_metadata(&metadata);
        if identity.same_file_and_permissions(&post_identity) {
            *identity = post_identity;
        }
        let seq = self.0.write_seq.fetch_add(1, Ordering::Release) + 1;
        Ok(WriteSnapshot { metadata, seq })
    }

    fn sync(&self, target_seq: u64) -> io::Result<()> {
        // Linux reports writeback errors once per open file description. Only
        // one sync runs at a time, but already-covered writers need not wait for it.
        let mut state = self.0.sync_state.lock().expect("lock is poisoned");
        loop {
            if self.0.sync_failed.load(Ordering::Acquire) {
                return Err(io::Error::other("cached file previously failed to sync"));
            }
            if state.synced_seq >= target_seq {
                return Ok(());
            }
            if !state.in_progress {
                state.in_progress = true;
                break;
            }
            state = self.0.sync_done.wait(state).expect("lock is poisoned");
        }
        let covered_seq = self.0.write_seq.load(Ordering::Acquire);
        drop(state);

        let result = self.0.file.sync_all();
        let mut state = self.0.sync_state.lock().expect("lock is poisoned");
        state.in_progress = false;
        if result.is_ok() {
            state.synced_seq = state.synced_seq.max(covered_seq);
        } else {
            self.0.sync_failed.store(true, Ordering::Release);
        }
        drop(state);
        self.0.sync_done.notify_all();
        result
    }

    /// Checks whether two handles share the same open descriptor.
    pub(super) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(test)]
    /// Counts owners of the open descriptor for eviction assertions.
    pub(super) fn strong_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

fn open_write_with_options(path: &Path, mut options: OpenOptions) -> io::Result<OpenedWriteFile> {
    let (file, access) = match options.read(true).write(true).open(path) {
        Ok(file) => (file, Access::ReadWrite),
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            (options.read(false).open(path)?, Access::WriteOnly)
        }
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    Ok(OpenedWriteFile {
        file,
        access,
        metadata,
    })
}

fn read_exact_or_eof(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match platform::read_at(file, &mut buf[total..], offset + total as u64) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}
