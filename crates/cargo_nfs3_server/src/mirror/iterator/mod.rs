use std::mem;

use nfs3_server::fs_util::metadata_to_fattr3;
use nfs3_server::vfs::{
    DirEntry, DirEntryPlus, FileHandleU64, NextResult, ReadDirIterator, ReadDirPlusIterator,
};

mod active_directory;
use active_directory::{ActiveDirectory, YieldedEntry};

use super::{DirectoryCursor, Fs, ListingMode, ResolvedPath};

#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "Keep the active cursor inline rather than reallocating it for each entry"
)]
enum MirrorFsIterator<'a> {
    Reading(ActiveDirectory<'a>),
    Finished,
}

impl<'a> MirrorFsIterator<'a> {
    async fn take_next(&mut self, mode: ListingMode) -> NextResult<YieldedEntry<'a>> {
        match mem::replace(self, Self::Finished) {
            Self::Reading(directory) => directory.next(mode).await,
            Self::Finished => NextResult::Eof,
        }
    }
}

/// Implements the `ReadDirIterator` and `ReadDirPlusIterator` traits for the mirror filesystem.
/// Returns a resumable directory to the cache when a bounded reply stops reading.
#[derive(Debug)]
pub(super) struct CachedIterator<'a>(MirrorFsIterator<'a>);

impl<'a> CachedIterator<'a> {
    pub(super) const fn new(fs: &'a Fs, dir: ResolvedPath, cursor: DirectoryCursor) -> Self {
        Self(MirrorFsIterator::Reading(ActiveDirectory::new(
            fs, dir, cursor,
        )))
    }
}

impl Drop for CachedIterator<'_> {
    fn drop(&mut self) {
        if let MirrorFsIterator::Reading(directory) =
            mem::replace(&mut self.0, MirrorFsIterator::Finished)
        {
            directory.cache();
        }
    }
}

impl ReadDirIterator for CachedIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntry> {
        match self.0.take_next(ListingMode::NamesOnly).await {
            NextResult::Ok(yielded) => {
                self.0 = MirrorFsIterator::Reading(yielded.directory);
                NextResult::Ok(yielded.entry.entry)
            }
            NextResult::Err(e) => NextResult::Err(e),
            NextResult::Eof => NextResult::Eof,
        }
    }
}

impl ReadDirPlusIterator<FileHandleU64> for CachedIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        let yielded = match self.0.take_next(ListingMode::WithMetadata).await {
            NextResult::Ok(yielded) => yielded,
            NextResult::Eof => return NextResult::Eof,
            NextResult::Err(e) => return NextResult::Err(e),
        };
        self.0 = MirrorFsIterator::Reading(yielded.directory);
        let entry = yielded.entry.entry;
        let name_attributes = yielded
            .entry
            .metadata
            .map(|metadata| metadata_to_fattr3(entry.fileid, &metadata));

        NextResult::Ok(DirEntryPlus {
            fileid: entry.fileid,
            name: entry.name,
            cookie: entry.cookie,
            name_attributes,
            name_handle: Some(FileHandleU64::new(entry.fileid)),
        })
    }
}
