#![expect(
    deprecated,
    reason = "The existing mirror backend retains the legacy filesystem utilities"
)]

mod directory_cursor;
mod file_cache;
mod iterator;
mod iterator_cache;
mod namespace_lock;
mod open_file;
mod path_check;
mod symbols_cache;
#[cfg(test)]
mod tests;

use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bytes::Bytes;
use directory_cursor::{DirectoryCursor, ListingMode};
use file_cache::{FileCache, Lookup};
use iterator::CachedIterator;
use iterator_cache::IteratorCache;
use namespace_lock::{NamespaceGuard, NamespaceLock, NamespaceReadGuard, NamespaceWriteProof};
use nfs3_server::fs_util::{metadata_to_fattr3, path_setattr};
use nfs3_server::nfs3_types::nfs3::{
    createverf3, fattr3, filename3, nfspath3, nfsstat3, sattr3, set_atime, set_gid3, set_mode3,
    set_mtime, set_size3, set_uid3, stable_how,
};
use nfs3_server::vfs::{
    FileHandleU64, NfsFileSystem, NfsReadFileSystem, ReadDirIterator, ReadDirPlusIterator,
    VFSCapabilities,
};
use open_file::{FileOpen, WriteSync};
use path_check::{
    PathCheckError, verify_candidate_parent_blocking, verify_parent_dir_blocking,
    verify_real_dir_blocking,
};
use symbols_cache::{
    CandidatePath, EntryName, HandleLookup, LookupName, ResolvedPath, SymbolsCache,
};
use tokio::fs::DirBuilder;
use tokio::task::spawn_blocking;
use tracing::debug;

use crate::string_ext::{FromOsString, IntoOsString};

#[derive(Debug)]
pub struct Fs {
    cache: SymbolsCache,
    file_cache: FileCache,
    iterator_cache: IteratorCache,
    namespace_lock: NamespaceLock,
}

impl Fs {
    pub fn new(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        let root = std::fs::canonicalize(root).unwrap_or_else(|error| {
            debug!(path = %root.display(), %error, "could not canonicalize export root");
            root.to_path_buf()
        });
        let namespace_lock = NamespaceLock::new();
        Self {
            cache: SymbolsCache::new(root),
            file_cache: FileCache::new(namespace_lock.clone()),
            iterator_cache: IteratorCache::new(),
            namespace_lock,
        }
    }

    fn resolve(&self, id: FileHandleU64) -> Result<ResolvedPath, nfsstat3> {
        self.cache.resolve(id).ok_or(nfsstat3::NFS3ERR_BADHANDLE)
    }

    async fn open_directory(
        &self,
        dirid: FileHandleU64,
        cookie: u64,
        mode: ListingMode,
    ) -> Result<CachedIterator<'_>, nfsstat3> {
        let dir = self.resolve(dirid)?;
        let guard = self.namespace_lock.read().await;
        let dir = match verify_real_dir(&guard, dir).await {
            Ok(dir) => dir,
            Err(error) => {
                if cookie != 0 && invalidates_cursor(&error) {
                    self.iterator_cache.take(dirid, cookie);
                }
                return Err(map_path_check_error(error));
            }
        };
        let cursor = if cookie == 0 {
            DirectoryCursor::open(dir.path(), mode)
                .await
                .map_err(map_io_error)?
        } else {
            self.iterator_cache.take(dirid, cookie).ok_or_else(|| {
                debug!(
                    directory = %dir.path().display(),
                    cookie,
                    "No cached directory cursor, returning BAD_COOKIE"
                );
                nfsstat3::NFS3ERR_BAD_COOKIE
            })?
        };
        let generation = guard.generation();
        drop(guard);
        Ok(CachedIterator::new(self, dir, cursor, generation))
    }
}

struct CheckedTarget {
    path: PathBuf,
    metadata: Metadata,
}

struct CreatedSymlink {
    dir: ResolvedPath,
    metadata: Metadata,
}

impl NfsReadFileSystem for Fs {
    type Handle = FileHandleU64;

    fn root_dir(&self) -> Self::Handle {
        SymbolsCache::ROOT_ID
    }

    /// A cached name keeps its handle even while absent; hits do not check disk.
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
            HandleLookup::Relative { dir, target } => {
                let guard = self.namespace_lock.read().await;
                verify_real_dir(&guard, dir)
                    .await
                    .map_err(map_lookup_parent_error)?;
                Ok(target)
            }
            HandleLookup::Miss { candidate, slot } => {
                let guard = self.namespace_lock.read().await;
                verify_lookup_candidate(&guard, candidate).await?;
                Ok(slot.insert())
            }
        }
    }

    async fn getattr(&self, id: &Self::Handle) -> Result<fattr3, nfsstat3> {
        let resolved = self.resolve(*id)?;
        let guard = self.namespace_lock.read().await;
        let target = checked_file_metadata(&guard, resolved).await?;

        Ok(metadata_to_fattr3(id.as_u64(), &target.metadata))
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
                let outcome = occupied
                    .read_if_same(offset, count)
                    .await
                    .map_err(map_io_error)?;
                match outcome {
                    file_cache::HitRead::Read(chunk) => return Ok((chunk.data, chunk.eof)),
                    file_cache::HitRead::Stale(entry) => entry,
                }
            }
            Lookup::Miss(entry) => entry,
        };
        let resolved = self.resolve(id)?;
        let chunk = map_regular_file(entry.open_and_read(resolved, offset, count).await)?;
        Ok((chunk.data, chunk.eof))
    }

    async fn readdir(
        &self,
        dirid: &Self::Handle,
        cookie: u64,
    ) -> Result<impl ReadDirIterator, nfsstat3> {
        self.open_directory(*dirid, cookie, ListingMode::NamesOnly)
            .await
    }

    async fn readdirplus(
        &self,
        dirid: &Self::Handle,
        cookie: u64,
    ) -> Result<impl ReadDirPlusIterator<Self::Handle>, nfsstat3> {
        self.open_directory(*dirid, cookie, ListingMode::WithMetadata)
            .await
    }

    async fn readlink(&self, id: &Self::Handle) -> Result<nfspath3<'_>, nfsstat3> {
        let resolved = self.resolve(*id)?;
        let guard = self.namespace_lock.read().await;
        let target = with_real_file_parents(&guard, resolved, |resolved| {
            fs::read_link(resolved.path()).map_err(|error| {
                tracing::warn!(
                    id = resolved.id().as_u64(),
                    path = %resolved.path().display(),
                    %error,
                    "failed to read symlink target"
                );
                if error.kind() == ErrorKind::NotFound {
                    nfsstat3::NFS3ERR_NOENT
                } else {
                    nfsstat3::NFS3ERR_INVAL
                }
            })
        })
        .await?;
        Ok(FromOsString::from_os_string(target.into_os_string()))
    }
}

async fn verify_real_dir(
    _guard: &impl NamespaceGuard,
    dir: ResolvedPath,
) -> Result<ResolvedPath, PathCheckError> {
    spawn_blocking(move || {
        verify_real_dir_blocking(&dir)?;
        Ok(dir)
    })
    .await
    .expect("blocking task panicked")
}

async fn verify_lookup_candidate(
    _guard: &NamespaceReadGuard,
    candidate: CandidatePath,
) -> Result<(), nfsstat3> {
    spawn_blocking(move || {
        verify_candidate_parent_blocking(&candidate).map_err(map_lookup_parent_error)?;
        fs::symlink_metadata(candidate.path()).map_err(map_io_error)?;
        Ok(())
    })
    .await
    .expect("blocking task panicked")
}

async fn with_real_file_parents<T: Send + 'static>(
    _guard: &NamespaceReadGuard,
    resolved: ResolvedPath,
    op: impl FnOnce(ResolvedPath) -> Result<T, nfsstat3> + Send + 'static,
) -> Result<T, nfsstat3> {
    spawn_blocking(move || {
        verify_parent_dir_blocking(resolved.ancestors_below_root())
            .map_err(map_path_check_error)?;
        op(resolved)
    })
    .await
    .expect("blocking task panicked")
}

async fn checked_file_metadata(
    guard: &NamespaceReadGuard,
    resolved: ResolvedPath,
) -> Result<CheckedTarget, nfsstat3> {
    with_real_file_parents(guard, resolved, |resolved| {
        let metadata = fs::symlink_metadata(resolved.path()).map_err(map_io_error)?;
        Ok(CheckedTarget {
            path: resolved.into_path(),
            metadata,
        })
    })
    .await
}

fn map_lookup_parent_error(error: PathCheckError) -> nfsstat3 {
    match error {
        PathCheckError::Io(error) if error.kind() == ErrorKind::NotFound => {
            nfsstat3::NFS3ERR_BADHANDLE
        }
        error => map_path_check_error(error),
    }
}

fn map_path_check_error(error: PathCheckError) -> nfsstat3 {
    match error {
        PathCheckError::NotDirectory => nfsstat3::NFS3ERR_NOTDIR,
        PathCheckError::AncestorNotDirectory => nfsstat3::NFS3ERR_STALE,
        PathCheckError::Io(error) => map_io_error(error),
    }
}

fn invalidates_cursor(error: &PathCheckError) -> bool {
    match error {
        PathCheckError::NotDirectory | PathCheckError::AncestorNotDirectory => true,
        PathCheckError::Io(error) => error.kind() == ErrorKind::NotFound,
    }
}

async fn create_verified_symlink(
    _proof: &NamespaceWriteProof,
    dir: ResolvedPath,
    target: std::ffi::OsString,
    path: PathBuf,
) -> Result<CreatedSymlink, nfsstat3> {
    spawn_blocking(move || {
        verify_real_dir_blocking(&dir).map_err(map_path_check_error)?;
        open_file::create_symlink_blocking(target, &path).map_err(map_io_error)?;
        let metadata = fs::symlink_metadata(path).map_err(map_io_error)?;
        Ok(CreatedSymlink { dir, metadata })
    })
    .await
    .expect("blocking task panicked")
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

fn map_regular_file<T>(result: Result<FileOpen<T>, PathCheckError>) -> Result<T, nfsstat3> {
    match result.map_err(map_path_check_error)? {
        FileOpen::Opened(value) => Ok(value),
        FileOpen::NotRegularFile => Err(nfsstat3::NFS3ERR_INVAL),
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
        let resolved = self.resolve(*id)?;
        let guard = self.namespace_lock.read().await;
        let CheckedTarget {
            path,
            metadata: meta,
        } = checked_file_metadata(&guard, resolved).await?;
        let meta = if meta.is_symlink() {
            if matches!(setattr.size, set_size3::Some(_)) {
                return Err(nfsstat3::NFS3ERR_INVAL);
            }
            if !matches!(setattr.mode, set_mode3::None)
                || !matches!(setattr.uid, set_uid3::None)
                || !matches!(setattr.gid, set_gid3::None)
                || !matches!(setattr.atime, set_atime::DONT_CHANGE)
                || !matches!(setattr.mtime, set_mtime::DONT_CHANGE)
            {
                return Err(nfsstat3::NFS3ERR_NOTSUPP);
            }
            meta
        } else {
            path_setattr(&path, &setattr).await?;
            tokio::fs::symlink_metadata(&path)
                .await
                .map_err(map_io_error)?
        };
        Ok(metadata_to_fattr3(id.as_u64(), &meta))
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
                let outcome = occupied
                    .write_if_same(offset, &data, sync)
                    .await
                    .map_err(map_io_error)?;
                match outcome {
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
        let resolved = self.resolve(id)?;
        let written = map_regular_file(entry.open_and_write(resolved, offset, data, sync).await)?;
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
        let dir = self.resolve(*dirid)?;
        let file_path = dir.join(name);

        let size = match attr.size {
            set_size3::Some(size) => Some(size),
            set_size3::None => None,
        };
        let open_and_resize = move |path, proof| async move {
            let dir = verify_real_dir(&proof, dir)
                .await
                .map_err(map_path_check_error)?;
            open_file::create_regular_file(path, size)
                .await
                .map_err(map_io_error)?;
            Ok(dir)
        };
        let dir = if size == Some(0) {
            self.file_cache
                .with_replaced_path(file_path, open_and_resize)
                .await
        } else {
            self.file_cache
                .with_invalidated_path(file_path, open_and_resize)
                .await
        }?;

        let file_id = self.cache.get_or_insert(&dir, name);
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
        let dir = self.resolve(*dirid)?;
        let file_path = dir.join(name);

        let dir = self
            .file_cache
            .with_replaced_path(file_path, move |file_path, proof| async move {
                let dir = verify_real_dir(&proof, dir)
                    .await
                    .map_err(map_path_check_error)?;
                tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&file_path)
                    .await
                    .map_err(map_io_error)?;
                Ok(dir)
            })
            .await?;

        Ok(self.cache.get_or_insert(&dir, name))
    }

    async fn mkdir(
        &self,
        dirid: &Self::Handle,
        dirname: &filename3<'_>,
        attr: sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let name = EntryName::new(dirname.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir = self.resolve(*dirid)?;
        let new_dir_path = dir.join(name);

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
        let dir = self
            .file_cache
            .with_replaced_path(new_dir_path, move |path, proof| async move {
                let dir = verify_real_dir(&proof, dir)
                    .await
                    .map_err(map_path_check_error)?;
                builder.create(&path).await.map_err(map_io_error)?;
                Ok(dir)
            })
            .await?;

        let new_dir_id = self.cache.get_or_insert(&dir, name);
        let fattr = self
            .setattr(
                &new_dir_id,
                sattr3 {
                    size: set_size3::None,
                    ..attr
                },
            )
            .await?;
        Ok((new_dir_id, fattr))
    }

    async fn remove(&self, dirid: &Self::Handle, filename: &filename3<'_>) -> Result<(), nfsstat3> {
        let name = EntryName::new(filename.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir = self.resolve(*dirid)?;
        let file_path = dir.join(name);

        self.file_cache
            .with_replaced_path(file_path, move |file_path, proof| async move {
                verify_real_dir(&proof, dir)
                    .await
                    .map_err(map_path_check_error)?;
                let metadata = tokio::fs::symlink_metadata(&file_path)
                    .await
                    .map_err(map_io_error)?;
                if metadata.is_dir() {
                    tokio::fs::remove_dir(&file_path).await
                } else {
                    tokio::fs::remove_file(&file_path).await
                }
                .map_err(map_io_error)
            })
            .await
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

        let from_dir = self.resolve(*from_dirid)?;
        if from_dirid == to_dirid && from_name == to_name {
            let guard = self.namespace_lock.read().await;
            verify_real_dir(&guard, from_dir)
                .await
                .map_err(map_path_check_error)?;
            return Ok(());
        }

        let to_dir = self.resolve(*to_dirid)?;
        let from_path = from_dir.join(from_name);
        let to_path = to_dir.join(to_name);
        self.file_cache
            .with_renamed_paths(from_path, to_path, move |from, to, proof| async move {
                verify_real_dir(&proof, from_dir)
                    .await
                    .map_err(map_path_check_error)?;
                verify_real_dir(&proof, to_dir)
                    .await
                    .map_err(map_path_check_error)?;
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
        _attr: &sattr3,
    ) -> Result<(Self::Handle, fattr3), nfsstat3> {
        let name = EntryName::new(linkname.as_os_str()).ok_or(nfsstat3::NFS3ERR_INVAL)?;
        let dir = self.resolve(*dirid)?;
        let link_path = dir.join(name);
        let target_path = symlink.0.as_os_str().to_os_string();

        let created = self
            .file_cache
            .with_replaced_path(link_path, move |path, proof| async move {
                create_verified_symlink(&proof, dir, target_path, path).await
            })
            .await?;
        let link_id = self.cache.get_or_insert(&created.dir, name);
        Ok((
            link_id,
            metadata_to_fattr3(link_id.as_u64(), &created.metadata),
        ))
    }

    async fn commit(&self, id: &Self::Handle, _offset: u64, _count: u32) -> Result<(), nfsstat3> {
        let id = *id;
        match self.file_cache.lookup_writable(id).await {
            Lookup::Hit(occupied) => occupied.sync_all().await.map_err(map_io_error),
            Lookup::Miss(entry) => {
                let resolved = self.resolve(id)?;
                map_regular_file(entry.open_and_sync(resolved).await)
            }
        }
    }
}
