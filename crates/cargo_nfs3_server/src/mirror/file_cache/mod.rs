mod file;

#[cfg(test)]
mod tests;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use file::CachedFile;
use moka::future::Cache;
use nfs3_server::nfs3_types::nfs3::nfsstat3;
use nfs3_server::vfs::FileHandleU64;
use tokio::sync::{RwLock, RwLockWriteGuard};

const DEFAULT_TIME_TO_LIVE: Duration = Duration::from_secs(5);
const DEFAULT_MAX_CAPACITY: u64 = 128;

pub(super) struct FileCache {
    cache: Cache<FileHandleU64, Arc<CachedFile>>,
    invalidation_lock: RwLock<()>,
}

impl FileCache {
    fn new(time_to_live: Duration, max_capacity: u64) -> Self {
        let builder = Cache::builder()
            .max_capacity(max_capacity)
            .time_to_live(time_to_live);
        // On Windows, delayed reclamation of a cached value must not keep its
        // descriptor open during a filesystem mutation.
        #[cfg(windows)]
        let builder = builder.async_eviction_listener(|_, file: Arc<CachedFile>, _| {
            Box::pin(async move { file.close().await })
        });
        Self {
            cache: builder.build(),
            invalidation_lock: RwLock::new(()),
        }
    }

    pub(super) async fn read(
        &self,
        handle: FileHandleU64,
        path: impl FnOnce() -> Result<PathBuf, nfsstat3>,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        if let Some(cached) = self.cache.get(&handle).await
            && let Some(result) = cached.read(offset, count).await?
        {
            return Ok(result);
        }

        let mut path = Ok(path);
        loop {
            let cached = {
                let _guard = self.invalidation_lock.read().await;
                self.cache
                    .entry(handle)
                    .or_try_insert_with(async {
                        let path = match path {
                            Ok(resolve) => resolve()?,
                            Err(path) => path,
                        };
                        CachedFile::open_read(path).await
                    })
                    .await
                    .map_err(|error| *error)?
                    .into_value()
            };
            if let Some(result) = cached.read(offset, count).await? {
                return Ok(result);
            }
            // Windows eviction closed this descriptor before the read started.
            path = Err(cached.path().to_owned());
        }
    }

    /// Prevents misses from opening and caching a file until the mutation finishes.
    pub(super) async fn lock_for_invalidation(&self) -> InvalidationGuard<'_> {
        InvalidationGuard {
            cache: self,
            _guard: self.invalidation_lock.write().await,
        }
    }
}

impl Default for FileCache {
    fn default() -> Self {
        Self::new(DEFAULT_TIME_TO_LIVE, DEFAULT_MAX_CAPACITY)
    }
}

impl fmt::Debug for FileCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileCache")
            .field("entry_count", &self.cache.entry_count())
            .finish_non_exhaustive()
    }
}

pub(super) struct InvalidationGuard<'a> {
    cache: &'a FileCache,
    _guard: RwLockWriteGuard<'a, ()>,
}

impl InvalidationGuard<'_> {
    pub(super) async fn invalidate(&self, handle: FileHandleU64) {
        self.cache.cache.invalidate(&handle).await;
        self.cache.cache.run_pending_tasks().await;
    }

    pub(super) async fn invalidate_dir(&self, dir_path: &Path) {
        let cache = &self.cache.cache;
        let handles: Vec<_> = cache
            .iter()
            .filter_map(|(handle, file)| file.path().starts_with(dir_path).then_some(*handle))
            .collect();
        for handle in handles {
            cache.invalidate(&handle).await;
        }
        cache.run_pending_tasks().await;
    }
}
