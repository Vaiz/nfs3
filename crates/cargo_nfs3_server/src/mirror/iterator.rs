use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use nfs3_server::fs_util::metadata_to_fattr3;
use nfs3_server::nfs3_types::nfs3::nfsstat3;
use nfs3_server::vfs::{
    DirEntry, DirEntryPlus, FileHandleU64, NextResult, ReadDirIterator, ReadDirPlusIterator,
};
use tracing::debug;

use super::{CachedIteratorInfo, IteratorCache, SymbolsCache};
use crate::string_ext::FromOsString;

#[derive(Debug)]
pub(crate) struct MirrorFsIterator {
    root_path: PathBuf,
    cache: Arc<SymbolsCache>,
    dirid: FileHandleU64,
    state: Option<CachedIteratorInfo>,
    pending_entry: Option<DirEntry>,
    /// Direct reference to the iterator cache for Drop implementation
    iterator_cache: Arc<IteratorCache>,
}

impl MirrorFsIterator {
    pub(crate) fn new(
        root_path: PathBuf,
        cache: Arc<SymbolsCache>,
        iterator_cache: Arc<IteratorCache>,
        dirid: FileHandleU64,
        mut state: CachedIteratorInfo,
        cookie: u64,
    ) -> Self {
        let cookie = if cookie == 0 { state.cookie } else { cookie };
        let pending_entry = if cookie == state.cookie {
            None
        } else {
            state.last_entry.take()
        };
        state.cookie = cookie;
        state.previous_cookie = cookie;
        state.last_entry = None;
        Self {
            root_path,
            cache,
            dirid,
            state: Some(state),
            pending_entry,
            iterator_cache,
        }
    }

    /// Common logic for getting the next directory entry and creating a handle
    async fn next_entry_common(&mut self) -> NextResult<DirEntry> {
        let Some(state) = self.state.as_mut() else {
            return NextResult::Eof;
        };

        if let Some(entry) = self.pending_entry.take() {
            state.record_entry(entry.clone());
            return NextResult::Ok(entry);
        }

        match state.read_dir.next_entry().await {
            Ok(Some(entry)) => {
                let name = entry.file_name();

                let handle = match self.cache.symbols_path(self.dirid) {
                    Ok(parent_symbols) => match self.cache.lookup(&parent_symbols, &name, false) {
                        Ok(handle) => handle,
                        Err(e) => return NextResult::Err(e),
                    },
                    Err(e) => return NextResult::Err(e),
                };

                let entry = DirEntry {
                    fileid: handle.as_u64(),
                    name: FromOsString::from_os_string(name),
                    cookie: state.cookie + 1,
                };
                state.record_entry(entry.clone());

                NextResult::Ok(entry)
            }
            Ok(None) => {
                self.state = None;
                NextResult::Eof
            }
            Err(_) => NextResult::Err(nfsstat3::NFS3ERR_IO),
        }
    }
}

impl Drop for MirrorFsIterator {
    fn drop(&mut self) {
        if let Some(mut state) = self.state.take() {
            // The bounded response can reject the last yielded entry after reading it.
            if let Some(entry) = self.pending_entry.take() {
                state.record_entry(entry);
            }
            debug!(
                "Cached iterator state for dir_id: {} at cookie: {:#018x}",
                self.dirid.as_u64(),
                state.cookie
            );
            self.iterator_cache
                .cache_state(self.dirid, state, Instant::now());
        }
    }
}

impl ReadDirIterator for MirrorFsIterator {
    async fn next(&mut self) -> NextResult<DirEntry> {
        self.next_entry_common().await
    }
}

impl ReadDirPlusIterator<FileHandleU64> for MirrorFsIterator {
    async fn next(&mut self) -> NextResult<DirEntryPlus<FileHandleU64>> {
        loop {
            match self.next_entry_common().await {
                NextResult::Ok(entry) => {
                    let handle = FileHandleU64::new(entry.fileid);
                    let path = {
                        if let Ok(relative_path) = self.cache.handle_to_path(handle) {
                            self.root_path.join(&relative_path)
                        } else {
                            debug!("Invalid handle for entry: {:?}", handle);
                            continue;
                        }
                    };

                    let fattr = tokio::fs::symlink_metadata(&path).await.map_or_else(
                        |_| {
                            debug!("Failed to get metadata for: {:?}", path);
                            None
                        },
                        |metadata| Some(metadata_to_fattr3(handle.as_u64(), &metadata)),
                    );

                    let dir_entry_plus = DirEntryPlus {
                        fileid: handle.as_u64(),
                        name: entry.name,
                        cookie: entry.cookie,
                        name_attributes: fattr,
                        name_handle: Some(handle),
                    };

                    return NextResult::Ok(dir_entry_plus);
                }
                NextResult::Err(e) => return NextResult::Err(e),
                NextResult::Eof => return NextResult::Eof,
            }
        }
    }
}
