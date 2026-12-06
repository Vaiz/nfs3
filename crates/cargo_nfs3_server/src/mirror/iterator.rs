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
    cookie: u64,
}

impl<'a> MirrorFsIterator<'a> {
    pub(super) const fn new(
        fs: &'a Fs,
        dirid: FileHandleU64,
        dir_path: PathBuf,
        cursor: DirectoryCursor,
        cookie: u64,
    ) -> Self {
        Self {
            fs,
            dirid,
            dir_path,
            cursor: Some(cursor),
            cookie,
        }
    }

    /// Leave `cookie` unchanged until `next` delivers the complete entry.
    async fn peek(&mut self) -> NextResult<DirEntry> {
        let Some(cursor) = self.cursor.as_mut() else {
            return NextResult::Eof;
        };
        if let Some((before, entry)) = &cursor.last
            && self.cookie == *before
        {
            return NextResult::Ok(entry.clone());
        }

        match cursor.stream.next_entry().await {
            Ok(Some(entry)) => {
                let name = entry.file_name();
                let handle = match self.fs.cache.lookup_by_id(self.dirid, &name, false) {
                    Ok(handle) => handle,
                    Err(e) => return NextResult::Err(e),
                };
                let entry = DirEntry {
                    fileid: handle.as_u64(),
                    name: FromOsString::from_os_string(name),
                    cookie: self.fs.iterator_cache.next_cookie(),
                };
                cursor.last = Some((self.cookie, entry.clone()));
                NextResult::Ok(entry)
            }
            Ok(None) => {
                self.cursor = None;
                NextResult::Eof
            }
            Err(_) => NextResult::Err(nfsstat3::NFS3ERR_IO),
        }
    }
}

impl Drop for MirrorFsIterator<'_> {
    fn drop(&mut self) {
        if let Some(cursor) = self.cursor.take()
            && cursor.last.is_some()
        {
            self.fs.iterator_cache.put(self.dirid, cursor);
        }
    }
}

impl ReadDirIterator for MirrorFsIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntry> {
        let result = self.peek().await;
        if let NextResult::Ok(entry) = &result {
            self.cookie = entry.cookie;
        }
        result
    }
}

impl ReadDirPlusIterator<FileHandleU64> for MirrorFsIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        let entry = match self.peek().await {
            NextResult::Ok(entry) => entry,
            NextResult::Eof => return NextResult::Eof,
            NextResult::Err(e) => return NextResult::Err(e),
        };
        let path = self.dir_path.join(entry.name.as_os_str());
        let attributes = tokio::fs::symlink_metadata(&path)
            .await
            .inspect_err(|error| {
                debug!(?path, %error, "Failed to get directory entry metadata");
            })
            .ok()
            .map(|metadata| metadata_to_fattr3(entry.fileid, &metadata));

        self.cookie = entry.cookie;
        NextResult::Ok(DirEntryPlus {
            fileid: entry.fileid,
            name: entry.name,
            cookie: entry.cookie,
            name_attributes: attributes,
            name_handle: Some(FileHandleU64::new(entry.fileid)),
        })
    }
}
