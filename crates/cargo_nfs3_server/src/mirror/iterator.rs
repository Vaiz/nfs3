use std::path::PathBuf;

use nfs3_server::fs_util::metadata_to_fattr3;
use nfs3_server::nfs3_types::nfs3::nfsstat3;
use nfs3_server::vfs::{
    DirEntry, DirEntryPlus, FileHandleU64, NextResult, ReadDirIterator, ReadDirPlusIterator,
};
use tracing::debug;

use super::{DirectoryCursor, Fs};
use crate::string_ext::{FromOsString, IntoOsString};

/// Implements the `ReadDirIterator` and `ReadDirPlusIterator` traits for the mirror filesystem.
#[derive(Debug)]
pub(super) struct MirrorFsIterator<'a> {
    fs: &'a Fs,
    dirid: FileHandleU64,
    dir_path: PathBuf,
    cursor: Option<DirectoryCursor>,
    replay: Option<DirEntry>,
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
        Self {
            fs,
            dirid,
            dir_path,
            cursor: Some(cursor),
            replay,
        }
    }
}

impl ReadDirIterator for MirrorFsIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntry> {
        if let Some(entry) = self.replay.take() {
            return NextResult::Ok(entry);
        }
        let Some(mut cursor) = self.cursor.take() else {
            return NextResult::Eof;
        };
        let name = match cursor.stream.next_entry().await {
            Ok(Some(entry)) => entry.file_name(),
            Ok(None) => return NextResult::Eof,
            Err(_) => return NextResult::Err(nfsstat3::NFS3ERR_IO),
        };
        let handle = match self.fs.cache.lookup_by_id(self.dirid, &name, false) {
            Ok(handle) => handle,
            Err(e) => return NextResult::Err(e),
        };
        let entry = DirEntry {
            fileid: handle.as_u64(),
            name: FromOsString::from_os_string(name),
            cookie: self.fs.iterator_cache.next_cookie(),
        };
        let before = cursor.last.as_ref().map_or(0, |(_, last)| last.cookie);
        cursor.last = Some((before, entry.clone()));
        self.cursor = Some(cursor);
        NextResult::Ok(entry)
    }
}

impl Drop for MirrorFsIterator<'_> {
    fn drop(&mut self) {
        if let Some(cursor) = self.cursor.take().filter(|cursor| cursor.last.is_some()) {
            self.fs.iterator_cache.put(self.dirid, cursor);
        }
    }
}

impl ReadDirPlusIterator<FileHandleU64> for MirrorFsIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        let entry = match ReadDirIterator::next(self).await {
            NextResult::Ok(entry) => entry,
            NextResult::Eof => return NextResult::Eof,
            NextResult::Err(e) => return NextResult::Err(e),
        };
        let path = self.dir_path.join(entry.name.as_os_str());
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
