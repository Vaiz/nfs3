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

/// Implements the `ReadDirIterator` and `ReadDirPlusIterator` traits for the mirror filesystem.
#[derive(Debug)]
pub(super) enum MirrorFsIterator<'a> {
    Replay(ActiveDirectory<'a>, DirEntry),
    Reading(ActiveDirectory<'a>),
    Finished,
}

impl<'a> MirrorFsIterator<'a> {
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
        match replay {
            Some(entry) => Self::Replay(directory, entry),
            None => Self::Reading(directory),
        }
    }
}

impl ReadDirIterator for MirrorFsIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntry> {
        let (directory, entry) = match mem::replace(self, Self::Finished) {
            Self::Replay(directory, entry) => (directory, entry),
            Self::Reading(mut directory) => match directory.next().await {
                NextResult::Ok(entry) => (directory, entry),
                NextResult::Err(e) => return NextResult::Err(e),
                NextResult::Eof => return NextResult::Eof,
            },
            Self::Finished => return NextResult::Eof,
        };
        *self = Self::Reading(directory);
        NextResult::Ok(entry)
    }
}

impl ReadDirPlusIterator<FileHandleU64> for MirrorFsIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        let entry = match ReadDirIterator::next(self).await {
            NextResult::Ok(entry) => entry,
            NextResult::Eof => return NextResult::Eof,
            NextResult::Err(e) => return NextResult::Err(e),
        };
        let Self::Reading(directory) = self else {
            unreachable!("a returned entry leaves the iterator in the reading state");
        };
        let path = directory.path.join(entry.name.as_os_str());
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
