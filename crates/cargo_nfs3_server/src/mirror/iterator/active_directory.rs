use std::path::Path;

use nfs3_server::nfs3_types::nfs3::nfsstat3;
use nfs3_server::vfs::{DirEntry, NextResult};
use tracing::warn;

use super::{DirectoryCursor, Fs, ResolvedPath};
use crate::mirror::EntryName;
use crate::string_ext::FromOsString;

#[derive(Debug)]
pub(super) struct ActiveDirectory<'a> {
    fs: &'a Fs,
    dir: ResolvedPath,
    cursor: DirectoryCursor,
}

impl<'a> ActiveDirectory<'a> {
    pub(super) const fn new(fs: &'a Fs, dir: ResolvedPath, cursor: DirectoryCursor) -> Self {
        Self { fs, dir, cursor }
    }

    pub(super) async fn next(mut self) -> NextResult<(Self, DirEntry)> {
        loop {
            let name = match self.cursor.stream.next_entry().await {
                Ok(Some(entry)) => entry.file_name(),
                Ok(None) => return NextResult::Eof,
                Err(_) => return NextResult::Err(nfsstat3::NFS3ERR_IO),
            };
            let Some(entry_name) = EntryName::new(&name) else {
                warn!(
                    name = %name.display(),
                    directory = %self.dir.path().display(),
                    "skipping invalid directory entry name"
                );
                continue;
            };
            let handle = self.fs.cache.get_or_insert(&self.dir, entry_name);
            let entry = DirEntry {
                fileid: handle.as_u64(),
                name: FromOsString::from_os_string(name),
                cookie: self.fs.iterator_cache.next_cookie(),
            };
            let before = self.cursor.last.as_ref().map_or(0, |(_, last)| last.cookie);
            self.cursor.last = Some((before, entry.clone()));
            return NextResult::Ok((self, entry));
        }
    }

    pub(super) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(super) fn cache(self) {
        if self.cursor.last.is_some() {
            self.fs.iterator_cache.put(self.dir.id(), self.cursor);
        }
    }
}
