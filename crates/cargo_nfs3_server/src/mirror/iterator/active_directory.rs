use std::path::PathBuf;

use nfs3_server::nfs3_types::nfs3::nfsstat3;
use nfs3_server::vfs::{DirEntry, FileHandleU64, NextResult};

use super::{DirectoryCursor, Fs};
use crate::string_ext::FromOsString;

#[derive(Debug)]
pub(in crate::mirror) struct ActiveDirectory<'a> {
    fs: &'a Fs,
    dirid: FileHandleU64,
    pub(super) path: PathBuf,
    cursor: Option<DirectoryCursor>,
}

impl<'a> ActiveDirectory<'a> {
    pub(super) const fn new(
        fs: &'a Fs,
        dirid: FileHandleU64,
        path: PathBuf,
        cursor: DirectoryCursor,
    ) -> Self {
        Self {
            fs,
            dirid,
            path,
            cursor: Some(cursor),
        }
    }

    pub(super) async fn next(&mut self) -> NextResult<DirEntry> {
        let mut cursor = self.cursor.take().expect("active directory has a cursor");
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

impl Drop for ActiveDirectory<'_> {
    fn drop(&mut self) {
        if let Some(cursor) = self.cursor.take().filter(|cursor| cursor.last.is_some()) {
            self.fs.iterator_cache.put(self.dirid, cursor);
        }
    }
}
