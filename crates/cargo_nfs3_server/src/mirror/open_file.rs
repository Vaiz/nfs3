use std::fs::{File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;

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
    /// The file or its open-time metadata changed; no bytes were read.
    Stale,
}

#[derive(Debug)]
struct OpenFileInner {
    file: File,
    path: PathBuf,
    cacheable: bool,
    identity: FileIdentity,
}

/// Shared read-only descriptor, original path, and open-time metadata used to validate reuse.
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
        Ok(Self(Arc::new(OpenFileInner {
            file,
            path,
            cacheable,
            identity,
        })))
    }

    /// Returns the original path used to open the descriptor.
    pub(super) fn path(&self) -> &Path {
        &self.0.path
    }

    /// Returns whether the descriptor is eligible for reuse by the cache.
    pub(super) fn is_cacheable(&self) -> bool {
        self.0.cacheable
    }

    /// Reads up to `count` bytes at `offset` without relying on a shared cursor.
    pub(super) async fn read(&self, offset: u64, count: u32) -> io::Result<ReadChunk> {
        let file = self.clone();
        tokio::task::spawn_blocking(move || file.read_blocking(offset, count)).await?
    }

    fn read_blocking(&self, offset: u64, count: u32) -> io::Result<ReadChunk> {
        self.read_with_len(self.0.file.metadata()?.len(), offset, count)
    }

    /// Reads only if both path and descriptor still match the open-time metadata.
    /// Unix checks device, inode, mode, owner, group, and status-change time.
    /// Windows uses a best-effort comparison without unsafe FFI.
    pub(super) async fn read_if_same(&self, offset: u64, count: u32) -> io::Result<ReadOutcome> {
        let file = self.clone();
        tokio::task::spawn_blocking(move || {
            let link_meta = std::fs::symlink_metadata(file.path())?;
            let file_meta = file.0.file.metadata()?;
            if !link_meta.file_type().is_file()
                || !file_meta.is_file()
                || FileIdentity::from_metadata(&link_meta) != file.0.identity
                || FileIdentity::from_metadata(&file_meta) != file.0.identity
            {
                return Ok(ReadOutcome::Stale);
            }
            file.read_with_len(file_meta.len(), offset, count)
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
        let to_read = u64::from(count).min(len - offset);
        let target_len = usize::try_from(to_read)
            .map_err(|error| io::Error::new(ErrorKind::InvalidInput, error))?;
        let mut buf = vec![0; target_len];
        let total = read_exact_or_eof(&self.0.file, &mut buf, offset)?;
        buf.truncate(total);
        let eof = total < target_len || offset.saturating_add(total as u64) >= len;
        Ok(ReadChunk {
            data: Bytes::from(buf),
            eof,
        })
    }

    #[cfg(test)]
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

fn read_exact_or_eof(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match read_at(file, &mut buf[total..], offset + total as u64) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    ctime: i64,
    ctime_nsec: i64,
}

#[cfg(unix)]
impl FileIdentity {
    fn from_metadata(metadata: &Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;

        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            mode: metadata.mode(),
            uid: metadata.uid(),
            gid: metadata.gid(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        }
    }
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
struct FileIdentity {
    creation_time: u64,
    last_write_time: u64,
    file_size: u64,
    file_attributes: u32,
}

#[cfg(windows)]
impl FileIdentity {
    fn from_metadata(metadata: &Metadata) -> Self {
        use std::os::windows::fs::MetadataExt;

        Self {
            creation_time: metadata.creation_time(),
            last_write_time: metadata.last_write_time(),
            file_size: metadata.file_size(),
            file_attributes: metadata.file_attributes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_reads_preserve_offsets_and_eof() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, b"abcdef").unwrap();
        let file = OpenFile::open_read(path).await.unwrap();
        assert!(file.is_cacheable());

        let (first, second) = tokio::join!(file.read(1, 2), file.read(4, 9));
        let first = first.unwrap();
        let second = second.unwrap();
        assert_eq!((first.data, first.eof), (Bytes::from_static(b"bc"), false));
        assert_eq!((second.data, second.eof), (Bytes::from_static(b"ef"), true));
        for (offset, count, eof) in [(5, 0, false), (6, 0, true), (u64::MAX, 1, true)] {
            let chunk = file.read(offset, count).await.unwrap();
            assert_eq!((chunk.data, chunk.eof), (Bytes::new(), eof));
        }
    }

    #[tokio::test]
    async fn directories_are_not_readable_as_files() {
        let dir = tempfile::tempdir().unwrap();
        let error = OpenFile::open_read(dir.path().to_owned())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::IsADirectory);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cached_descriptor_is_stale_after_permission_change() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        std::fs::write(&path, b"file").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let file = OpenFile::open_read(path.clone()).await.unwrap();
        assert!(matches!(
            file.read_if_same(0, 4).await.unwrap(),
            ReadOutcome::Read(_)
        ));

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(matches!(
            file.read_if_same(0, 4).await.unwrap(),
            ReadOutcome::Stale
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinks_are_readable_but_not_cacheable() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("target"), b"file").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("target", &link).unwrap();
        let file = OpenFile::open_read(link).await.unwrap();
        assert!(!file.is_cacheable());
        let chunk = file.read(0, 4).await.unwrap();
        assert_eq!((chunk.data, chunk.eof), (Bytes::from_static(b"file"), true));
    }
}
