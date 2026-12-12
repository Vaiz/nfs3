#![expect(
    deprecated,
    reason = "The existing mirror backend retains the legacy filesystem utilities"
)]

mod directory_cursor;
mod file_cache;
mod iterator;
mod iterator_cache;
mod open_file;
mod symbols_cache;
#[cfg(test)]
mod tests;

use std::future::ready;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use directory_cursor::DirectoryCursor;
use file_cache::{FileCache, Lookup};
use iterator::CachedIterator;
use iterator_cache::IteratorCache;
use nfs3_server::fs_util::{metadata_to_fattr3, path_setattr};
use nfs3_server::nfs3_types::nfs3::{
    createverf3, fattr3, filename3, nfspath3, nfsstat3, sattr3, set_gid3, set_mode3, set_size3,
    set_uid3, stable_how,
};
use nfs3_server::vfs::{
    FileHandleU64, NfsFileSystem, NfsReadFileSystem, ReadDirIterator, ReadDirPlusIterator,
    VFSCapabilities,
};
use open_file::{OpenFile, ReadOutcome, WriteOpen, WriteOutcome};
use symbols_cache::SymbolsCache;
use tokio::fs::DirBuilder;
use tracing::debug;

use crate::string_ext::{FromOsString, IntoOsString};

#[derive(Debug)]
pub struct Fs {
    root: PathBuf,
    cache: SymbolsCache,
    file_cache: FileCache,
    iterator_cache: Arc<IteratorCache>,
}

impl Fs {
    pub fn new(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        let cache = SymbolsCache::new(root.clone());

        Self {
            root,
            cache,
            file_cache: FileCache::new(),
            iterator_cache: IteratorCache::new(),
        }
    }

    fn path(&self, id: FileHandleU64) -> Result<PathBuf, nfsstat3> {
        let relative_path = self.cache.handle_to_path(id)?;
        Ok(self.root.join(relative_path))
    }

    async fn get_or_create_iterator(
        &self,
        dirid: FileHandleU64,
        cookie: u64,
    ) -> Result<CachedIterator<'_>, nfsstat3> {
        let dir_path = self.path(dirid)?;
        let cursor = if cookie == 0 {
            let metadata = tokio::fs::symlink_metadata(&dir_path)
                .await
                .map_err(|_io_error| nfsstat3::NFS3ERR_NOENT)?;
            if !metadata.is_dir() {
                return Err(nfsstat3::NFS3ERR_NOTDIR);
            }
            let read_dir = tokio::fs::read_dir(&dir_path)
                .await
                .map_err(|_io_error| nfsstat3::NFS3ERR_IO)?;
            DirectoryCursor::new(read_dir)
        } else {
            self.iterator_cache.take(dirid, cookie).ok_or_else(|| {
                debug!(
                    directory = %dir_path.display(),
                    cookie,
                    "No cached directory cursor, returning BAD_COOKIE"
                );
                nfsstat3::NFS3ERR_BAD_COOKIE
            })?
        };
        Ok(CachedIterator::new(self, dirid, dir_path, cursor, cookie))
    }
}

impl NfsReadFileSystem for Fs {
    type Handle = FileHandleU64;

    fn root_dir(&self) -> Self::Handle {
        SymbolsCache::ROOT_ID
    }

    #[allow(
        unknown_lints, // TODO: Remove once CI uses Rust 1.98 or newer.
        clippy::unused_async_trait_impl,
        reason = "Dropping an unpolled lookup must not touch the backing filesystem or populate the cache"
    )]
    async fn lookup(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
    ) -> Result<Self::Handle, nfsstat3> {
        self.cache.lookup_by_id(*dirid, filename.as_os_str(), true)
    }

    async fn getattr(&self, id: &Self::Handle) -> Result<fattr3, nfsstat3> {
        let path = self.path(*id)?;
        let metadata = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(map_io_error)?;

        Ok(metadata_to_fattr3(id.as_u64(), &metadata))
    }

    async fn read(
        &self,
        id: &Self::Handle,
        offset: u64,
        count: u32,
    ) -> Result<(Bytes, bool), nfsstat3> {
        let id = *id;
        // Symbol handles are never remapped, and only resolved handles can be cached.
        let entry = match self.file_cache.lookup(id) {
            Lookup::Hit(occupied) => match occupied.file().read_if_same(offset, count).await {
                Ok(ReadOutcome::Read(chunk)) => return Ok((chunk.data, chunk.eof)),
                Ok(ReadOutcome::Stale) => occupied.evict_for_reopen(),
                Err(error) => {
                    occupied.remove();
                    return Err(map_io_error(error));
                }
            },
            Lookup::Miss(entry) => entry,
        };
        let path = self.path(id)?;
        let file = OpenFile::open_read(path).await.map_err(map_io_error)?;
        let chunk = file.read(offset, count).await.map_err(map_io_error)?;
        entry.insert(&file);
        Ok((chunk.data, chunk.eof))
    }

    async fn readdir(
        &self,
        dirid: &Self::Handle,
        cookie: u64,
    ) -> Result<impl ReadDirIterator, nfsstat3> {
        self.get_or_create_iterator(*dirid, cookie).await
    }

    async fn readdirplus(
        &self,
        dirid: &Self::Handle,
        cookie: u64,
    ) -> Result<impl ReadDirPlusIterator<Self::Handle>, nfsstat3> {
        self.get_or_create_iterator(*dirid, cookie).await
    }

    async fn readlink(&self, id: &Self::Handle) -> Result<nfspath3<'_>, nfsstat3> {
        let path = self.path(*id)?;
        match tokio::fs::read_link(&path).await {
            Ok(target) => Ok(FromOsString::from_os_str(target.as_os_str())),
            Err(e) => {
                tracing::warn!(id = id.as_u64(), path = %path.display(), error = %e, "failed to read symlink target");
                if e.kind() == std::io::ErrorKind::NotFound {
                    Err(nfsstat3::NFS3ERR_NOENT)
                } else {
                    Err(nfsstat3::NFS3ERR_BADTYPE)
                }
            }
        }
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "Used directly with Result::map_err"
)]
fn map_io_error(err: std::io::Error) -> nfsstat3 {
    match err.kind() {
        ErrorKind::NotFound => nfsstat3::NFS3ERR_NOENT,
        ErrorKind::PermissionDenied => nfsstat3::NFS3ERR_ACCES,
        ErrorKind::AlreadyExists => nfsstat3::NFS3ERR_EXIST,
        ErrorKind::IsADirectory => nfsstat3::NFS3ERR_ISDIR,
        ErrorKind::NotADirectory => nfsstat3::NFS3ERR_NOTDIR,
        ErrorKind::ReadOnlyFilesystem => nfsstat3::NFS3ERR_ROFS,
        ErrorKind::Unsupported => nfsstat3::NFS3ERR_NOTSUPP,
        ErrorKind::CrossesDevices => nfsstat3::NFS3ERR_XDEV,
        _ => nfsstat3::NFS3ERR_IO,
    }
}

impl NfsFileSystem for Fs {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadWrite
    }

    async fn setattr(&self, id: &Self::Handle, setattr: sattr3) -> Result<fattr3, nfsstat3> {
        let path = self.path(*id)?;
        path_setattr(&path, &setattr).await?;
        self.getattr(id).await
    }

    async fn write(
        &self,
        id: &Self::Handle,
        offset: u64,
        data: Bytes,
        _stable: stable_how,
    ) -> Result<(fattr3, stable_how), nfsstat3> {
        let id = *id;
        let entry = match self.file_cache.lookup_writable(id) {
            Lookup::Hit(occupied) => match occupied.file().write_if_same(offset, &data).await {
                Ok(WriteOutcome::Written(metadata)) => {
                    return Ok((
                        metadata_to_fattr3(id.as_u64(), &metadata),
                        stable_how::FILE_SYNC,
                    ));
                }
                Ok(WriteOutcome::Stale) => occupied.evict_for_reopen(),
                Err(error) => {
                    occupied.remove();
                    return Err(map_io_error(error));
                }
            },
            Lookup::Miss(entry) => entry,
        };
        let path = self.path(id)?;
        let WriteOpen::Opened(file) = OpenFile::open_write(path).await.map_err(map_io_error)?
        else {
            return Err(nfsstat3::NFS3ERR_INVAL);
        };
        // Publish the upgrade before writes can make racing readers see stale metadata.
        let inserted = entry.insert(&file);
        match file.write(offset, &data).await {
            Ok(metadata) => Ok((
                metadata_to_fattr3(id.as_u64(), &metadata),
                stable_how::FILE_SYNC,
            )),
            Err(error) => {
                if let Some(occupied) = inserted {
                    occupied.remove();
                }
                Err(map_io_error(error))
            }
        }
    }

    async fn create(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
        attr: sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let dir_path = self.path(*dirid)?;
        let file_path = dir_path.join(filename.as_os_str());

        self.file_cache
            .with_invalidated_paths(&[&file_path], async {
                let file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .open(&file_path)
                    .await?;
                if let set_size3::Some(size) = attr.size {
                    file.set_len(size).await?;
                }
                Ok(())
            })
            .await
            .map_err(map_io_error)?;

        // Register the file in the cache
        let file_id = self
            .cache
            .lookup_by_id(*dirid, filename.as_os_str(), true)?;

        let fattr = self.setattr(&file_id, attr).await?;
        Ok((file_id, fattr))
    }

    async fn create_exclusive(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
        _createverf: createverf3,
    ) -> Result<Self::Handle, nfsstat3> {
        let dir_path = self.path(*dirid)?;
        let file_path = dir_path.join(filename.as_os_str());

        self.file_cache
            .with_invalidated_paths(&[&file_path], async {
                tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&file_path)
                    .await?;
                Ok(())
            })
            .await
            .map_err(map_io_error)?;

        // Register the file in the cache
        let file_id = self
            .cache
            .lookup_by_id(*dirid, filename.as_os_str(), true)?;

        Ok(file_id)
    }

    async fn mkdir(
        &self,
        dirid: &Self::Handle,
        dirname: &filename3<'_>,
        attr: sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let dir_path = self.path(*dirid)?;
        let new_dir_path = dir_path.join(dirname.as_os_str());

        let builder = DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            let mut builder = builder;
            if let set_mode3::Some(mode) = attr.mode {
                // Match path_setattr's permission policy before the directory is visible.
                builder.mode((mode | 0o200) & 0o777);
            }
            builder
        };
        self.file_cache
            .with_invalidated_paths(&[&new_dir_path], builder.create(&new_dir_path))
            .await
            .map_err(map_io_error)?;

        let attr = sattr3 {
            size: set_size3::None,
            ..attr
        };
        path_setattr(&new_dir_path, &attr).await?;

        // Register the directory in the cache
        let new_dir_id = self.cache.lookup_by_id(*dirid, dirname.as_os_str(), true)?;

        let fattr = self.getattr(&new_dir_id).await?;
        Ok((new_dir_id, fattr))
    }

    async fn remove(&self, dirid: &Self::Handle, filename: &filename3<'_>) -> Result<(), nfsstat3> {
        let dir_path = self.path(*dirid)?;
        let file_path = dir_path.join(filename.as_os_str());

        let metadata = tokio::fs::symlink_metadata(&file_path)
            .await
            .map_err(map_io_error)?;
        self.file_cache
            .with_invalidated_paths(&[&file_path], async {
                if metadata.is_dir() {
                    tokio::fs::remove_dir(&file_path).await
                } else {
                    tokio::fs::remove_file(&file_path).await
                }
            })
            .await
            .map_err(map_io_error)
    }

    async fn rename<'a>(
        &self,
        from_dirid: &Self::Handle,
        from_filename: &filename3<'a>,
        to_dirid: &Self::Handle,
        to_filename: &filename3<'a>,
    ) -> Result<(), nfsstat3> {
        // Validate filenames - "." and ".." are not allowed
        let from_name = from_filename.as_os_str();
        let to_name = to_filename.as_os_str();

        if from_name == "." || from_name == ".." || to_name == "." || to_name == ".." {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }

        let from_dir_path = self.path(*from_dirid)?;
        let from_path = from_dir_path.join(from_name);

        let to_dir_path = self.path(*to_dirid)?;
        let to_path = to_dir_path.join(to_name);

        // Check if source and target are the same (no-op)
        if from_dirid == to_dirid && from_filename == to_filename {
            return Ok(());
        }

        // Check source exists
        let from_metadata = tokio::fs::symlink_metadata(&from_path)
            .await
            .map_err(map_io_error)?;

        // Check if target exists
        if let Ok(to_metadata) = tokio::fs::symlink_metadata(&to_path).await {
            // Both must be compatible types
            if from_metadata.is_dir() != to_metadata.is_dir() {
                return Err(nfsstat3::NFS3ERR_EXIST);
            }

            // If target is a directory, it must be empty
            if to_metadata.is_dir() {
                let mut read_dir = tokio::fs::read_dir(&to_path).await.map_err(map_io_error)?;
                if read_dir.next_entry().await.map_err(map_io_error)?.is_some() {
                    return Err(nfsstat3::NFS3ERR_NOTEMPTY);
                }
            }
        }

        self.file_cache
            .with_invalidated_paths(
                &[&from_path, &to_path],
                tokio::fs::rename(&from_path, &to_path),
            )
            .await
            .map_err(map_io_error)?;

        // Invalidate cache entries
        let _ = self
            .cache
            .lookup_by_id(*from_dirid, from_filename.as_os_str(), false);
        let _ = self
            .cache
            .lookup_by_id(*to_dirid, to_filename.as_os_str(), false);

        Ok(())
    }

    async fn symlink<'a>(
        &self,
        dirid: &Self::Handle,
        linkname: &filename3<'a>,
        symlink: &nfspath3<'a>,
        attr: &sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let dir_path = self.path(*dirid)?;
        let link_path = dir_path.join(linkname.as_os_str());
        let target_path = symlink.0.as_os_str();

        #[cfg(unix)]
        let op = tokio::fs::symlink(target_path, &link_path);
        #[cfg(windows)]
        let op = tokio::fs::symlink_file(target_path, &link_path);
        self.file_cache
            .with_invalidated_paths(&[&link_path], op)
            .await
            .map_err(map_io_error)?;

        // Register the symlink in the cache
        let link_id = self
            .cache
            .lookup_by_id(*dirid, linkname.as_os_str(), true)?;

        // Apply attributes if specified (mode, uid, gid)
        if !matches!(attr.mode, set_mode3::None)
            || !matches!(attr.uid, set_uid3::None)
            || !matches!(attr.gid, set_gid3::None)
        {
            // Note: Setting attributes on symlinks is tricky, many systems don't support it
            // We'll try but ignore errors
            let _ = self.setattr(&link_id, attr.clone()).await;
        }

        let fattr = self.getattr(&link_id).await?;
        Ok((link_id, fattr))
    }

    fn commit(
        &self,
        _id: &Self::Handle,
        _offset: u64,
        _count: u32,
    ) -> impl Future<Output = Result<(), nfsstat3>> + Send {
        // Successful writes are already durable.
        ready(Ok(()))
    }
}
