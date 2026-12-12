use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nfs3_server::nfs3_types::nfs3::nfsstat3;
#[cfg(windows)]
use tokio::sync::RwLock;

use super::super::map_io_error;

#[derive(Debug)]
pub(super) struct CachedFile {
    path: PathBuf,
    #[cfg(not(windows))]
    file: Arc<File>,
    #[cfg(windows)]
    file: Arc<RwLock<Option<File>>>,
}

impl CachedFile {
    pub(super) async fn open_read(path: PathBuf) -> Result<Arc<Self>, nfsstat3> {
        tokio::task::spawn_blocking(move || {
            let file = File::open(&path)
                .and_then(|file| {
                    if file.metadata()?.is_dir() {
                        return Err(ErrorKind::IsADirectory.into());
                    }
                    Ok(file)
                })
                .map_err(|error| {
                    tracing::warn!(path = %path.display(), %error, "failed to open file for reading");
                    map_io_error(error)
                })?;
            Ok(Arc::new(Self {
                path,
                #[cfg(not(windows))]
                file: Arc::new(file),
                #[cfg(windows)]
                file: Arc::new(RwLock::new(Some(file))),
            }))
        })
        .await
        .map_err(|error| {
            tracing::warn!(%error, "file open task failed");
            nfsstat3::NFS3ERR_SERVERFAULT
        })?
    }

    pub(super) async fn read(
        &self,
        offset: u64,
        count: u32,
    ) -> Result<Option<(Vec<u8>, bool)>, nfsstat3> {
        #[cfg(not(windows))]
        let file = Arc::clone(&self.file);
        #[cfg(windows)]
        let file = Arc::clone(&self.file).read_owned().await;

        tokio::task::spawn_blocking(move || {
            #[cfg(not(windows))]
            let file = Some(file.as_ref());
            #[cfg(windows)]
            let file = file.as_ref();
            file.map(|file| Self::read_from(file, offset, count))
                .transpose()
        })
        .await
        .map_err(|error| {
            tracing::warn!(path = %self.path.display(), %error, "file read task failed");
            nfsstat3::NFS3ERR_SERVERFAULT
        })?
        .map_err(|error| {
            tracing::warn!(path = %self.path.display(), offset, count, %error, "failed to read file");
            map_io_error(error)
        })
    }

    fn read_from(file: &File, offset: u64, count: u32) -> io::Result<(Vec<u8>, bool)> {
        let len = file.metadata()?.len();
        if offset >= len || count == 0 {
            return Ok((Vec::new(), offset >= len));
        }

        let to_read = u64::from(count).min(len - offset);
        let target_len = usize::try_from(to_read)
            .map_err(|error| io::Error::new(ErrorKind::InvalidInput, error))?;
        let mut buf = vec![0; target_len];
        let mut total = 0;
        while total < target_len {
            let position = offset + total as u64;
            #[cfg(unix)]
            let result = std::os::unix::fs::FileExt::read_at(file, &mut buf[total..], position);
            #[cfg(windows)]
            let result =
                std::os::windows::fs::FileExt::seek_read(file, &mut buf[total..], position);
            match result {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }

        buf.truncate(total);
        let eof = total < target_len || offset.saturating_add(total as u64) >= len;
        Ok((buf, eof))
    }

    #[cfg(windows)]
    pub(super) async fn close(&self) {
        drop(self.file.write().await.take());
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}
