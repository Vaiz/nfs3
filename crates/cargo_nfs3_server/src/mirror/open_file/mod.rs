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

/// Reports whether the platform can identify both entries as the same inode.
pub(super) fn same_inode(a: &Metadata, b: &Metadata) -> bool {
    platform::same_inode(a, b)
}

/// Creates or resizes a regular file without following a final symlink.
pub(super) async fn create_regular_file(path: PathBuf, size: Option<u64>) -> io::Result<()> {
    tokio::task::spawn_blocking(move || {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => check_create_target(&metadata)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let file = platform::open_for_create(&path)?;
        check_create_target(&file.metadata()?)?;
        if let Some(size) = size {
            file.set_len(size)?;
        }
        Ok(())
    })
    .await?
}

fn check_create_target(metadata: &Metadata) -> io::Result<()> {
    if is_regular_not_directory(metadata)? {
        Ok(())
    } else {
        Err(ErrorKind::AlreadyExists.into())
    }
}

fn is_regular_not_directory(metadata: &Metadata) -> io::Result<bool> {
    if metadata.is_dir() {
        Err(ErrorKind::IsADirectory.into())
    } else {
        Ok(metadata.is_file())
    }
}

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

/// Result of opening a path without accepting non-regular files.
/// Read opens report directories as `IsADirectory` instead.
#[derive(Debug)]
pub(super) enum FileOpen<T> {
    Opened(T),
    NotRegularFile,
}

/// A descriptor and the first chunk read from it.
#[derive(Debug)]
pub(super) struct OpenedRead {
    pub(super) file: OpenFile,
    pub(super) chunk: ReadChunk,
}

/// Result of validating a cached descriptor before writing to it.
#[derive(Debug)]
pub(super) enum WriteOutcome {
    Written(Metadata),
    /// The descriptor cannot be reused; no bytes were written.
    Stale,
}

/// Whether a write must reach stable storage before it returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WriteSync {
    Deferred,
    Durable,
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

#[derive(Clone, Copy)]
enum SyncTarget {
    Write(u64),
    AfterEpoch(u64),
}

#[derive(Debug, Default)]
struct SyncState {
    synced_seq: u64,
    completed_epoch: u64,
    in_progress: bool,
}

impl SyncState {
    const fn covers(&self, target: SyncTarget) -> bool {
        match target {
            SyncTarget::Write(seq) => self.synced_seq >= seq,
            SyncTarget::AfterEpoch(epoch) => self.completed_epoch > epoch,
        }
    }
}

#[derive(Debug)]
struct OpenFileInner {
    file: File,
    path: PathBuf,
    access: Access,
    cacheable: bool,
    identity: RwLock<FileIdentity>,
    write_seq: AtomicU64,
    started_epoch: AtomicU64,
    sync_state: Mutex<SyncState>,
    sync_done: Condvar,
    sync_failed: AtomicBool,
    #[cfg(test)]
    fail_next_sync: AtomicBool,
    #[cfg(test)]
    sync_pause: Mutex<Option<SyncPause>>,
}

#[cfg(test)]
#[derive(Debug)]
struct SyncPause {
    entered: tokio::sync::oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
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
    /// Opens and reads a regular file, following symlinks and rejecting directories.
    /// Only regular files whose validation metadata matches before and after open are cacheable.
    pub(super) fn open_and_read_blocking(
        path: PathBuf,
        offset: u64,
        count: u32,
    ) -> io::Result<FileOpen<OpenedRead>> {
        let FileOpen::Opened((file, len)) = Self::open_read_with_len(path)? else {
            return Ok(FileOpen::NotRegularFile);
        };
        let chunk = file.read_with_len(len, offset, count)?;
        Ok(FileOpen::Opened(OpenedRead { file, chunk }))
    }

    #[cfg(test)]
    pub(super) fn open_read_blocking(path: PathBuf) -> io::Result<FileOpen<Self>> {
        match Self::open_read_with_len(path)? {
            FileOpen::Opened((file, _)) => Ok(FileOpen::Opened(file)),
            FileOpen::NotRegularFile => Ok(FileOpen::NotRegularFile),
        }
    }

    fn open_read_with_len(path: PathBuf) -> io::Result<FileOpen<(Self, u64)>> {
        let link_meta = std::fs::symlink_metadata(&path)?;
        let regular = if link_meta.is_symlink() {
            is_regular_not_directory(&std::fs::metadata(&path)?)?
        } else {
            is_regular_not_directory(&link_meta)?
        };
        if !regular {
            return Ok(FileOpen::NotRegularFile);
        }
        let file = platform::open_read_file(&path)?;
        let file_meta = file.metadata()?;
        if !is_regular_not_directory(&file_meta)? {
            return Ok(FileOpen::NotRegularFile);
        }
        let identity = FileIdentity::from_metadata(&file_meta);
        let cacheable = link_meta.is_file() && FileIdentity::from_metadata(&link_meta) == identity;
        Ok(FileOpen::Opened((
            Self::new(file, path, Access::ReadOnly, cacheable, identity),
            file_meta.len(),
        )))
    }

    /// Opens a regular file for reading and writing, or for writing only if
    /// read access is denied. Write-only descriptors are not cacheable.
    pub(super) fn open_write_blocking(path: PathBuf) -> io::Result<FileOpen<Self>> {
        let link_meta = std::fs::symlink_metadata(&path)?;
        if !link_meta.file_type().is_file() {
            return Ok(FileOpen::NotRegularFile);
        }
        let Some(opened) = platform::open_regular_write_file(&path, &link_meta)? else {
            return Ok(FileOpen::NotRegularFile);
        };
        let file_identity = FileIdentity::from_metadata(&opened.metadata);
        let cacheable = FileIdentity::from_metadata(&link_meta) == file_identity;
        Ok(FileOpen::Opened(Self::new(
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
            started_epoch: AtomicU64::new(0),
            sync_state: Mutex::new(SyncState::default()),
            sync_done: Condvar::new(),
            sync_failed: AtomicBool::new(false),
            #[cfg(test)]
            fail_next_sync: AtomicBool::new(false),
            #[cfg(test)]
            sync_pause: Mutex::new(None),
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

    #[cfg(test)]
    fn read_blocking(&self, offset: u64, count: u32) -> io::Result<ReadChunk> {
        self.read_with_len(self.0.file.metadata()?.len(), offset, count)
    }

    /// Reads only if both path and descriptor still match the recorded metadata.
    /// Unix checks device, inode, mode, owner, group, and status-change time.
    /// Windows uses a best-effort comparison without unsafe FFI.
    pub(super) fn read_if_same_blocking(&self, offset: u64, count: u32) -> io::Result<ReadOutcome> {
        let metadata = {
            let identity = self.0.identity.read().expect("lock is poisoned");
            self.metadata_if_same(&identity)?
        };
        let Some(metadata) = metadata else {
            return Ok(ReadOutcome::Stale);
        };
        self.read_with_len(metadata.len(), offset, count)
            .map(ReadOutcome::Read)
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

    /// Writes at `offset`, refreshes the recorded metadata, and syncs if requested.
    pub(super) fn write_blocking(
        &self,
        offset: u64,
        data: &[u8],
        sync: WriteSync,
    ) -> io::Result<Metadata> {
        let snapshot = {
            let mut identity = self.0.identity.write().expect("lock is poisoned");
            if self.has_sync_failed() {
                return Err(io::Error::other("cached file previously failed to sync"));
            }
            self.write_and_refresh(offset, data, &mut identity)?
        };
        if sync == WriteSync::Durable {
            self.sync(SyncTarget::Write(snapshot.seq))?;
        }
        Ok(snapshot.metadata)
    }

    /// Writes only if both path and descriptor match the recorded metadata,
    /// and syncs if requested.
    /// On Windows, metadata validation does not detect ACL-only changes.
    pub(super) fn write_if_same_blocking(
        &self,
        offset: u64,
        data: &[u8],
        sync: WriteSync,
    ) -> io::Result<WriteOutcome> {
        if self.has_sync_failed() {
            return Ok(WriteOutcome::Stale);
        }
        let snapshot = {
            let mut identity = self.0.identity.write().expect("lock is poisoned");
            if self.metadata_if_same(&identity)?.is_none() || self.has_sync_failed() {
                return Ok(WriteOutcome::Stale);
            }
            self.write_and_refresh(offset, data, &mut identity)?
        };
        if sync == WriteSync::Durable {
            self.sync(SyncTarget::Write(snapshot.seq))?;
        }
        Ok(WriteOutcome::Written(snapshot.metadata))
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

    /// Captures the sync epoch before scheduling a flush of this descriptor.
    pub(super) fn begin_sync(self) -> PendingSync {
        let epoch = self.0.started_epoch.load(Ordering::Acquire);
        PendingSync { file: self, epoch }
    }

    /// Flushes the entire descriptor without rechecking its path.
    pub(super) fn sync_all_blocking(&self) -> io::Result<()> {
        let epoch = self.0.started_epoch.load(Ordering::Acquire);
        self.sync(SyncTarget::AfterEpoch(epoch))
    }

    /// Returns whether a sync on this descriptor has failed.
    pub(super) fn has_sync_failed(&self) -> bool {
        self.0.sync_failed.load(Ordering::Acquire)
    }

    fn sync(&self, target: SyncTarget) -> io::Result<()> {
        // Linux reports writeback errors once per open file description. Only
        // one sync runs at a time, but already-covered writers need not wait for it.
        let mut state = self.0.sync_state.lock().expect("lock is poisoned");
        loop {
            if self.has_sync_failed() {
                return Err(io::Error::other("cached file previously failed to sync"));
            }
            if state.covers(target) {
                return Ok(());
            }
            if !state.in_progress {
                state.in_progress = true;
                break;
            }
            state = self.0.sync_done.wait(state).expect("lock is poisoned");
        }
        let covered_seq = self.0.write_seq.load(Ordering::Acquire);
        let epoch = self.0.started_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        drop(state);

        let result = self.sync_file();
        let mut state = self.0.sync_state.lock().expect("lock is poisoned");
        state.in_progress = false;
        if result.is_ok() {
            state.synced_seq = state.synced_seq.max(covered_seq);
            state.completed_epoch = epoch;
        } else {
            self.0.sync_failed.store(true, Ordering::Release);
        }
        drop(state);
        self.0.sync_done.notify_all();
        result
    }

    fn sync_file(&self) -> io::Result<()> {
        #[cfg(test)]
        {
            let pause = self.0.sync_pause.lock().unwrap().take();
            if let Some(pause) = pause {
                pause.entered.send(()).unwrap();
                pause.release.recv().unwrap();
            }
        }
        #[cfg(test)]
        if self.0.fail_next_sync.swap(false, Ordering::Relaxed) {
            return Err(ErrorKind::StorageFull.into());
        }
        self.0.file.sync_all()
    }

    #[cfg(test)]
    pub(in crate::mirror) fn fail_next_sync(&self) {
        self.0.fail_next_sync.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(in crate::mirror) fn pause_next_sync(
        &self,
        entered: tokio::sync::oneshot::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        *self.0.sync_pause.lock().unwrap() = Some(SyncPause { entered, release });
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

/// A descriptor and the epoch that a subsequent flush must advance past.
#[derive(Debug)]
pub(super) struct PendingSync {
    file: OpenFile,
    epoch: u64,
}

impl PendingSync {
    /// Borrows the descriptor for cache retirement or failure checks.
    pub(super) const fn file(&self) -> &OpenFile {
        &self.file
    }

    /// Waits for a flush that started after the captured epoch.
    pub(super) fn run(&self) -> io::Result<()> {
        self.file.sync(SyncTarget::AfterEpoch(self.epoch))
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
