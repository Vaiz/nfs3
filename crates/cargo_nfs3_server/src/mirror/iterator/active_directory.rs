use std::fs::Metadata;

use nfs3_server::vfs::{DirEntry, NextResult};

use super::{DirectoryCursor, Fs, ListingMode, ResolvedPath};
use crate::mirror::directory_cursor::{CursorStep, EntryIdentity};
use crate::mirror::{map_io_error, map_path_check_error, verify_real_dir};
use crate::string_ext::FromOsString;

pub(super) struct YieldedEntry<'a> {
    pub(super) directory: ActiveDirectory<'a>,
    pub(super) entry: DirEntry,
    pub(super) metadata: Option<Metadata>,
}

#[derive(Debug)]
pub(super) struct ActiveDirectory<'a> {
    fs: &'a Fs,
    dir: ResolvedPath,
    cursor: DirectoryCursor,
    verified_generation: u64,
}

impl<'a> ActiveDirectory<'a> {
    pub(super) const fn new(
        fs: &'a Fs,
        dir: ResolvedPath,
        cursor: DirectoryCursor,
        verified_generation: u64,
    ) -> Self {
        Self {
            fs,
            dir,
            cursor,
            verified_generation,
        }
    }

    pub(super) async fn next(self, mode: ListingMode) -> NextResult<YieldedEntry<'a>> {
        let Self {
            fs,
            mut dir,
            cursor,
            verified_generation,
        } = self;
        let guard = fs.namespace_lock.read().await;
        let generation = guard.generation();
        if verified_generation != generation {
            dir = match verify_real_dir(&guard, dir).await {
                Ok(dir) => dir,
                Err(error) => {
                    drop(cursor);
                    return NextResult::Err(map_path_check_error(error));
                }
            };
        }
        let step = cursor
            .next(mode, |name| {
                let handle = fs.cache.get_or_insert(&dir, name);
                EntryIdentity {
                    fileid: handle.as_u64(),
                    cookie: fs.iterator_cache.next_cookie(),
                }
            })
            .await;
        match step {
            Ok(CursorStep::Entry { cursor, entry }) => NextResult::Ok(YieldedEntry {
                directory: Self::new(fs, dir, cursor, generation),
                entry: DirEntry {
                    fileid: entry.fileid,
                    name: FromOsString::from_os_string(entry.name),
                    cookie: entry.cookie,
                },
                metadata: entry.metadata,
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
