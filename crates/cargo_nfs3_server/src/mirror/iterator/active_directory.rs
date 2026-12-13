use nfs3_server::vfs::{DirEntry, NextResult};

use super::{DirectoryCursor, Fs, ListingMode, ResolvedPath};
use crate::mirror::directory_cursor::{CursorStep, ListedEntry};
use crate::mirror::map_io_error;
use crate::string_ext::FromOsString;

pub(super) struct YieldedEntry<'a> {
    pub(super) directory: ActiveDirectory<'a>,
    pub(super) entry: ListedEntry,
}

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

    pub(super) async fn next(self, mode: ListingMode) -> NextResult<YieldedEntry<'a>> {
        let Self { fs, dir, cursor } = self;
        let step = cursor
            .next(mode, |name| {
                let handle = fs.cache.get_or_insert(&dir, name.as_entry_name());
                DirEntry {
                    fileid: handle.as_u64(),
                    name: FromOsString::from_os_string(name.into_os_string()),
                    cookie: fs.iterator_cache.next_cookie(),
                }
            })
            .await;
        match step {
            Ok(CursorStep::Entry { cursor, entry }) => NextResult::Ok(YieldedEntry {
                directory: Self::new(fs, dir, cursor),
                entry,
            }),
            Ok(CursorStep::Eof) => NextResult::Eof,
            Err(error) => NextResult::Err(map_io_error(error)),
        }
    }

    pub(super) fn cache(self) {
        if let Some(cursor) = self.cursor.into_resumable() {
            self.fs.iterator_cache.put(self.dir.id(), cursor);
        }
    }
}
