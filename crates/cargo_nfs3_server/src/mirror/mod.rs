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
use open_file::{FileOpen, OpenFile, WriteSync};
use symbols_cache::{EntryName, HandleLookup, LookupName, SymbolsCache};
use tokio::fs::DirBuilder;
use tracing::debug;

use crate::string_ext::{FromOsString, IntoOsString};

#[derive(Debug)]
pub struct Fs {
    cache: SymbolsCache,
    file_cache: FileCache,
    iterator_cache: Arc<IteratorCache>,
}

impl Fs {
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            cache: SymbolsCache::new(root.as_ref().to_path_buf()),
            file_cache: FileCache::new(),
            iterator_cache: IteratorCache::new(),
        }
    }

    fn path(&self, id: FileHandleU64) -> Result<PathBuf, nfsstat3> {
        self.cache.path(id).ok_or(nfsstat3::NFS3ERR_BADHANDLE)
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

    async fn lookup(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
    ) -> Result<Self::Handle, nfsstat3> {
        let name = LookupName::parse(filename.as_os_str()).ok_or(nfsstat3::NFS3ERR_NOENT)?;
        match self
            .cache
            .lookup(*dirid, name)
            .ok_or(nfsstat3::NFS3ERR_BADHANDLE)?
        {
            HandleLookup::Hit(id) => Ok(id),
            HandleLookup::Relative { dir_path, target } => {
                ensure_directory(&dir_path).await?;
                Ok(target)
            }
            HandleLookup::Miss(slot) => {
                verify_entry_exists(slot.path()).await?;
                Ok(slot.insert())
            }
        }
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
        let entry = match self.file_cache.lookup(id).await {
            Lookup::Hit(occupied) => {
                match occupied
                    .read_if_same(offset, count)
                    .await
                    .map_err(map_io_error)?
                {
                    file_cache::HitRead::Read(chunk) => return Ok((chunk.data, chunk.eof)),
                    file_cache::HitRead::Stale(entry) => entry,
                }
            }
            Lookup::Miss(entry) => entry,
        };
        let path = self.path(id)?;
        let FileOpen::Opened(file) = OpenFile::open_read(path).await.map_err(map_io_error)? else {
            return Err(nfsstat3::NFS3ERR_INVAL);
        };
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

async fn ensure_directory(dir_path: &Path) -> Result<(), nfsstat3> {
    match tokio::fs::symlink_metadata(dir_path).await {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(nfsstat3::NFS3ERR_NOTDIR),
        Err(err) if err.kind() == ErrorKind::NotFound => Err(nfsstat3::NFS3ERR_BADHANDLE),
        Err(err) => Err(map_io_error(err)),
    }
}

async fn verify_entry_exists(path: &Path) -> Result<(), nfsstat3> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                ensure_directory(parent).await?;
            }
            Err(nfsstat3::NFS3ERR_NOENT)
        }
        Err(err) => Err(map_io_error(err)),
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
        ErrorKind::StorageFull => nfsstat3::NFS3ERR_NOSPC,
        ErrorKind::QuotaExceeded => nfsstat3::NFS3ERR_DQUOT,
        _ => nfsstat3::NFS3ERR_IO,
    }
}

const fn committed_stability(sync: WriteSync) -> stable_how {
    match sync {
        WriteSync::Deferred => stable_how::UNSTABLE,
        WriteSync::Durable => stable_how::FILE_SYNC,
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
        stable: stable_how,
    ) -> Result<(fattr3, stable_how), nfsstat3> {
        let id = *id;
        let sync = match stable {
            stable_how::UNSTABLE => WriteSync::Deferred,
            stable_how::DATA_SYNC | stable_how::FILE_SYNC => WriteSync::Durable,
        };
        let entry = match self.file_cache.lookup_writable(id).await {
            Lookup::Hit(occupied) => {
                match occupied
                    .write_if_same(offset, &data, sync)
                    .await
                    .map_err(map_io_error)?
                {
                    file_cache::HitWrite::Written(written) => {
                        return Ok((
                            metadata_to_fattr3(id.as_u64(), &written.metadata),
                            committed_stability(written.sync),
                        ));
                    }
                    file_cache::HitWrite::Stale(entry) => entry,
                }
            }
            Lookup::Miss(entry) => entry,
        };
        let path = self.path(id)?;
        let FileOpen::Opened(file) = OpenFile::open_write(path).await.map_err(map_io_error)? else {
            return Err(nfsstat3::NFS3ERR_INVAL);
        };
        let written = entry
            .insert_and_write(file, offset, data, sync)
            .await
            .map_err(map_io_error)?;
        Ok((
            metadata_to_fattr3(id.as_u64(), &written.metadata),
            committed_stability(written.sync),
        ))
    }

    async fn create(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
        attr: sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let name = EntryName::new(filename.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir_path = self.path(*dirid)?;
        let file_path = dir_path.join(name);

        let size = match attr.size {
            set_size3::Some(size) => Some(size),
            set_size3::None => None,
        };
        let open_and_resize = move |path| open_file::create_regular_file(path, size);
        if size == Some(0) {
            self.file_cache
                .with_replaced_path(file_path, open_and_resize)
                .await
        } else {
            self.file_cache
                .with_invalidated_path(file_path, open_and_resize)
                .await
        }
        .map_err(map_io_error)?;

        let file_id = self
            .cache
            .get_or_insert(*dirid, name)
            .ok_or(nfsstat3::NFS3ERR_BADHANDLE)?;

        let fattr = self
            .setattr(
                &file_id,
                sattr3 {
                    size: set_size3::None,
                    ..attr
                },
            )
            .await?;
        Ok((file_id, fattr))
    }

    async fn create_exclusive(
        &self,
        dirid: &Self::Handle,
        filename: &filename3<'_>,
        _createverf: createverf3,
    ) -> Result<Self::Handle, nfsstat3> {
        let name = EntryName::new(filename.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir_path = self.path(*dirid)?;
        let file_path = dir_path.join(name);

        self.file_cache
            .with_replaced_path(file_path, |file_path| async move {
                tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&file_path)
                    .await?;
                Ok(())
            })
            .await
            .map_err(map_io_error)?;

        self.cache
            .get_or_insert(*dirid, name)
            .ok_or(nfsstat3::NFS3ERR_BADHANDLE)
    }

    async fn mkdir(
        &self,
        dirid: &Self::Handle,
        dirname: &filename3<'_>,
        attr: sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let name = EntryName::new(dirname.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir_path = self.path(*dirid)?;
        let new_dir_path = dir_path.join(name);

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
            .with_replaced_path(new_dir_path.clone(), move |path| async move {
                builder.create(path).await
            })
            .await
            .map_err(map_io_error)?;

        let attr = sattr3 {
            size: set_size3::None,
            ..attr
        };
        path_setattr(&new_dir_path, &attr).await?;

        let new_dir_id = self
            .cache
            .get_or_insert(*dirid, name)
            .ok_or(nfsstat3::NFS3ERR_BADHANDLE)?;

        let fattr = self.getattr(&new_dir_id).await?;
        Ok((new_dir_id, fattr))
    }

    async fn remove(&self, dirid: &Self::Handle, filename: &filename3<'_>) -> Result<(), nfsstat3> {
        let name = EntryName::new(filename.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir_path = self.path(*dirid)?;
        let file_path = dir_path.join(name);

        self.file_cache
            .with_replaced_path(file_path, |file_path| async move {
                let metadata = tokio::fs::symlink_metadata(&file_path).await?;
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
        let from_name = EntryName::new(from_filename.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let to_name = EntryName::new(to_filename.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;

        let from_dir_path = self.path(*from_dirid)?;
        let from_path = from_dir_path.join(from_name);

        let to_dir_path = self.path(*to_dirid)?;
        let to_path = to_dir_path.join(to_name);

        // Check if source and target are the same (no-op)
        if from_dirid == to_dirid && from_filename == to_filename {
            return Ok(());
        }

        self.file_cache
            .with_renamed_paths(from_path, to_path, |from, to| async move {
                let from_metadata = tokio::fs::symlink_metadata(&from)
                    .await
                    .map_err(map_io_error)?;
                if let Ok(to_metadata) = tokio::fs::symlink_metadata(&to).await {
                    if open_file::same_inode(&from_metadata, &to_metadata) {
                        return Ok(file_cache::RenameOutcome::NoOp);
                    }
                    if from_metadata.is_dir() != to_metadata.is_dir() {
                        return Err(nfsstat3::NFS3ERR_EXIST);
                    }
                    if to_metadata.is_dir() {
                        let mut read_dir = tokio::fs::read_dir(&to).await.map_err(map_io_error)?;
                        if read_dir.next_entry().await.map_err(map_io_error)?.is_some() {
                            return Err(nfsstat3::NFS3ERR_NOTEMPTY);
                        }
                    }
                }
                tokio::fs::rename(from, to).await.map_err(map_io_error)?;
                Ok(file_cache::RenameOutcome::Renamed)
            })
            .await?;

        Ok(())
    }

    async fn symlink<'a>(
        &self,
        dirid: &Self::Handle,
        linkname: &filename3<'a>,
        symlink: &nfspath3<'a>,
        attr: &sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let name = EntryName::new(linkname.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir_path = self.path(*dirid)?;
        let link_path = dir_path.join(name);
        let target_path = symlink.0.as_os_str().to_os_string();

        #[cfg(unix)]
        let op = move |path| tokio::fs::symlink(target_path, path);
        #[cfg(windows)]
        let op = move |path| tokio::fs::symlink_file(target_path, path);
        self.file_cache
            .with_replaced_path(link_path, op)
            .await
            .map_err(map_io_error)?;

        let link_id = self
            .cache
            .get_or_insert(*dirid, name)
            .ok_or(nfsstat3::NFS3ERR_BADHANDLE)?;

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

    async fn commit(&self, id: &Self::Handle, _offset: u64, _count: u32) -> Result<(), nfsstat3> {
        let id = *id;
        match self.file_cache.lookup_writable(id).await {
            Lookup::Hit(occupied) if occupied.has_sync_failed() => Err(nfsstat3::NFS3ERR_IO),
            Lookup::Hit(occupied) => occupied.sync_all().await.map_err(map_io_error),
            Lookup::Miss(entry) => {
                let path = self.path(id)?;
                if entry.has_sync_failed(&path) {
                    return Err(nfsstat3::NFS3ERR_IO);
                }
                match OpenFile::open_write(path).await.map_err(map_io_error)? {
                    FileOpen::Opened(file) => entry.sync_all(file).await.map_err(map_io_error),
                    FileOpen::NotRegularFile => Err(nfsstat3::NFS3ERR_INVAL),
                }
            }
        }
    }
}
