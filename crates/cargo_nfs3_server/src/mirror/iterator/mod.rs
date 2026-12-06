use std::mem;
use std::path::PathBuf;

use nfs3_server::fs_util::metadata_to_fattr3;
use nfs3_server::vfs::{
    DirEntry, DirEntryPlus, FileHandleU64, NextResult, ReadDirIterator, ReadDirPlusIterator,
};
use tracing::debug;

mod active_directory;
use active_directory::ActiveDirectory;

use super::{DirectoryCursor, Fs};
use crate::string_ext::IntoOsString;

#[derive(Debug)]
enum MirrorFsIterator<'a> {
    Replay(ActiveDirectory<'a>, DirEntry),
    Reading(ActiveDirectory<'a>),
    Finished,
}

impl<'a> MirrorFsIterator<'a> {
    async fn take_next(&mut self) -> NextResult<(ActiveDirectory<'a>, DirEntry)> {
        match mem::replace(self, Self::Finished) {
            Self::Replay(directory, entry) => NextResult::Ok((directory, entry)),
            Self::Reading(directory) => directory.next().await,
            Self::Finished => NextResult::Eof,
        }
    }
}

/// Implements the `ReadDirIterator` and `ReadDirPlusIterator` traits for the mirror filesystem.
/// Returns a resumable directory to the cache when a bounded reply stops reading.
#[derive(Debug)]
pub(super) struct CachedIterator<'a>(MirrorFsIterator<'a>);

impl<'a> CachedIterator<'a> {
    pub(super) fn new(
        fs: &'a Fs,
        dirid: FileHandleU64,
        dir_path: PathBuf,
        cursor: DirectoryCursor,
        cookie: u64,
    ) -> Self {
        // A bounded reply may have read one entry past its last returned cookie.
        let replay = cursor
            .last
            .as_ref()
            .filter(|(before, _)| *before == cookie)
            .map(|(_, entry)| entry.clone());
        let directory = ActiveDirectory::new(fs, dirid, dir_path, cursor);
        Self(match replay {
            Some(entry) => MirrorFsIterator::Replay(directory, entry),
            None => MirrorFsIterator::Reading(directory),
        })
    }
}

impl Drop for CachedIterator<'_> {
    fn drop(&mut self) {
        match mem::replace(&mut self.0, MirrorFsIterator::Finished) {
            MirrorFsIterator::Reading(directory) | MirrorFsIterator::Replay(directory, _) => {
                directory.cache();
            }
            MirrorFsIterator::Finished => {}
        }
    }
}

impl ReadDirIterator for CachedIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntry> {
        match self.0.take_next().await {
            NextResult::Ok((directory, entry)) => {
                self.0 = MirrorFsIterator::Reading(directory);
                NextResult::Ok(entry)
            }
            NextResult::Err(e) => NextResult::Err(e),
            NextResult::Eof => NextResult::Eof,
        }
    }
}

impl ReadDirPlusIterator<FileHandleU64> for CachedIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        let (directory, entry) = match self.0.take_next().await {
            NextResult::Ok(entry) => entry,
            NextResult::Eof => return NextResult::Eof,
            NextResult::Err(e) => return NextResult::Err(e),
        };
        let path = directory.path().join(entry.name.as_os_str());
        self.0 = MirrorFsIterator::Reading(directory);
        let attributes = tokio::fs::symlink_metadata(&path)
            .await
            .inspect_err(|error| {
                debug!(path = %path.display(), %error, "failed to get directory entry metadata");
            })
            .ok()
            .map(|metadata| metadata_to_fattr3(entry.fileid, &metadata));

        NextResult::Ok(DirEntryPlus {
            fileid: entry.fileid,
            name: entry.name,
            cookie: entry.cookie,
            name_attributes: attributes,
            name_handle: Some(FileHandleU64::new(entry.fileid)),
        })
    }
}
