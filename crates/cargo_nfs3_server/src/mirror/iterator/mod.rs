use nfs3_server::fs_util::metadata_to_fattr3;
use nfs3_server::vfs::{
    DirEntry, DirEntryPlus, FileHandleU64, NextResult, ReadDirIterator, ReadDirPlusIterator,
};

mod active_directory;
use active_directory::{ActiveDirectory, YieldedEntry};

use super::{DirectoryCursor, Fs, ListingMode, ResolvedPath};

/// Implements the `ReadDirIterator` and `ReadDirPlusIterator` traits for the mirror filesystem.
/// Returns a resumable directory to the cache when a bounded reply stops reading.
#[derive(Debug)]
pub(super) struct CachedIterator<'a>(Option<ActiveDirectory<'a>>);

impl<'a> CachedIterator<'a> {
    pub(super) const fn new(
        fs: &'a Fs,
        dir: ResolvedPath,
        cursor: DirectoryCursor,
        verified_generation: u64,
    ) -> Self {
        Self(Some(ActiveDirectory::new(
            fs,
            dir,
            cursor,
            verified_generation,
        )))
    }

    async fn take_next(&mut self, mode: ListingMode) -> NextResult<YieldedEntry<'a>> {
        match self.0.take() {
            Some(directory) => directory.next(mode).await,
            None => NextResult::Eof,
        }
    }
}

impl Drop for CachedIterator<'_> {
    fn drop(&mut self) {
        if let Some(directory) = self.0.take() {
            directory.cache();
        }
    }
}

impl ReadDirIterator for CachedIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntry> {
        match self.take_next(ListingMode::NamesOnly).await {
            NextResult::Ok(yielded) => {
                self.0 = Some(yielded.directory);
                NextResult::Ok(yielded.entry)
            }
            NextResult::Err(e) => NextResult::Err(e),
            NextResult::Eof => NextResult::Eof,
        }
    }
}

impl ReadDirPlusIterator<FileHandleU64> for CachedIterator<'_> {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        let yielded = match self.take_next(ListingMode::WithMetadata).await {
            NextResult::Ok(yielded) => yielded,
            NextResult::Eof => return NextResult::Eof,
            NextResult::Err(e) => return NextResult::Err(e),
        };
        self.0 = Some(yielded.directory);
        let entry = yielded.entry;
        let name_attributes = yielded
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
