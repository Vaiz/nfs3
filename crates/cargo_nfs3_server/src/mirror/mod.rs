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
use open_file::{OpenFile, ReadOutcome};
use symbols_cache::SymbolsCache;
use tokio::fs::DirBuilder;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, SeekFrom};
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
            Lookup::Hit(file) => match file.read_if_same(offset, count).await {
                Ok(ReadOutcome::Read(chunk)) => return Ok((chunk.data, chunk.eof)),
                Ok(ReadOutcome::Stale) => self.file_cache.evict_for_reopen(id),
                Err(error) => {
                    self.file_cache.remove(id);
                    return Err(map_io_error(error));
                }
            },
            Lookup::Miss(entry) => entry,
        };
        let path = self.path(id)?;
        let file = OpenFile::open_read(path).await.map_err(map_io_error)?;
        let chunk = file.read(offset, count).await.map_err(map_io_error)?;
        if file.is_cacheable() {
            entry.insert(file);
        }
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
        let path = self.path(*id)?;

        // Check if it's a regular file
        let metadata = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(map_io_error)?;

        if !metadata.is_file() {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }

        async {
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .await?;
            file.seek(SeekFrom::Start(offset)).await?;
            file.write_all(&data).await?;
            // Surface pending Tokio write errors before syncing to stable storage.
            file.flush().await?;
            file.sync_all().await
        }
        .await
        .map_err(map_io_error)?;

        let attr = self.getattr(id).await?;
        Ok((attr, stable_how::FILE_SYNC))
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

#[cfg(test)]
mod tests {
    use nfs3_server::vfs::{NextResult, ReadDirIterator};
    use tempfile::tempdir;
    use tokio::fs;

    use super::*;

    async fn create_test_fs_with_files(files: &[&str]) -> (tempfile::TempDir, Fs, FileHandleU64) {
        let temp_dir = tempdir().expect("failed to create temp directory");
        let root_path = temp_dir.path().to_path_buf();

        for file in files {
            fs::write(root_path.join(file), "content")
                .await
                .expect("failed to write test file");
        }

        let fs = Fs::new(&root_path);
        let root_handle = fs.root_dir();
        (temp_dir, fs, root_handle)
    }

    #[tokio::test]
    async fn unchecked_create_without_size_preserves_existing_content() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
        let (_, attr) = fs
            .create(&root, &b"file.txt".as_slice().into(), sattr3::default())
            .await
            .expect("create existing file");

        assert_eq!(attr.size, 7);
        assert_eq!(
            fs::read(temp_dir.path().join("file.txt")).await.unwrap(),
            b"content"
        );
    }

    #[tokio::test]
    async fn unchecked_create_with_smaller_size_preserves_existing_prefix() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
        let (_, attr) = fs
            .create(
                &root,
                &b"file.txt".as_slice().into(),
                sattr3 {
                    size: set_size3::Some(3),
                    ..Default::default()
                },
            )
            .await
            .expect("resize existing file");

        assert_eq!(attr.size, 3);
        assert_eq!(
            fs::read(temp_dir.path().join("file.txt")).await.unwrap(),
            b"con"
        );
    }

    #[tokio::test]
    async fn read_reports_eof_for_offsets_at_or_beyond_file_end() {
        let (_temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
        let file = fs
            .lookup(&root, &b"file.txt".as_slice().into())
            .await
            .expect("look up test file");

        for (offset, count, expected_eof) in [(6, 0, false), (7, 0, true), (8, 1, true)] {
            let (data, eof) = NfsReadFileSystem::read(&fs, &file, offset, count)
                .await
                .expect("read test file");
            assert_eq!(data.as_ref(), b"");
            assert_eq!(eof, expected_eof, "offset={offset}, count={count}");
        }
    }

    #[tokio::test]
    async fn read_after_remove_and_recreate() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
        let name = b"file".as_slice().into();
        let handle = fs.lookup(&root, &name).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

        fs.remove(&root, &name).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
        fs::write(temp_dir.path().join("file"), b"new")
            .await
            .unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
    }

    #[tokio::test]
    async fn read_observes_local_atomic_replacement() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
        let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

        let replacement = temp_dir.path().join("replacement");
        fs::write(&replacement, b"new").await.unwrap();
        fs::rename(replacement, temp_dir.path().join("file"))
            .await
            .unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
    }

    #[tokio::test]
    async fn read_observes_local_unlink_and_evicts_cached_handle() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
        let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);
        assert!(matches!(fs.file_cache.lookup(handle), Lookup::Hit(_)));

        fs::remove_file(temp_dir.path().join("file")).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
        assert!(matches!(fs.file_cache.lookup(handle), Lookup::Miss(_)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_observes_local_permission_revocation() {
        use std::os::unix::fs::PermissionsExt;

        let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
        let path = temp_dir.path().join("file");
        let handle = fs.lookup(&root, &b"file".as_slice().into()).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);
        let Lookup::Hit(original) = fs.file_cache.lookup(handle) else {
            panic!("expected a cached descriptor");
        };

        let permissions = std::fs::metadata(&path).unwrap().permissions();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let fresh = std::fs::File::open(&path);
        let result = fs.read(&handle, 0, 64).await;
        std::fs::set_permissions(&path, permissions).unwrap();

        if let Err(error) = fresh {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(result, Err(nfsstat3::NFS3ERR_ACCES));
            assert!(matches!(fs.file_cache.lookup(handle), Lookup::Miss(_)));
        } else {
            assert_eq!(result.unwrap().0, b"content"[..]);
            let Lookup::Hit(reopened) = fs.file_cache.lookup(handle) else {
                panic!("expected a reopened descriptor");
            };
            assert!(!original.ptr_eq(&reopened));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reading_symlink_observes_target_replacement_immediately() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["target"]).await;
        let target = temp_dir.path().join("target");
        let replacement = temp_dir.path().join("replacement");
        fs::write(&replacement, b"new").await.unwrap();
        fs::symlink("target", temp_dir.path().join("link"))
            .await
            .unwrap();
        let handle = fs.lookup(&root, &b"link".as_slice().into()).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

        fs::rename(replacement, target).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
    }

    #[tokio::test]
    async fn nfs_create_evicts_a_locally_deleted_file() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
        let name = b"file".as_slice().into();
        let handle = fs.lookup(&root, &name).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

        fs::remove_file(temp_dir.path().join("file")).await.unwrap();
        let (created, _) = fs.create(&root, &name, sattr3::default()).await.unwrap();
        assert_eq!(created, handle);
        fs.write(
            &created,
            0,
            Bytes::from_static(b"new"),
            stable_how::FILE_SYNC,
        )
        .await
        .unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"new"[..]);
    }

    #[tokio::test]
    async fn read_after_rename_over_cached_target() {
        assert_read_after_rename(false).await;
    }

    #[tokio::test]
    async fn read_after_rename_to_locally_removed_target() {
        assert_read_after_rename(true).await;
    }

    async fn assert_read_after_rename(remove_target_locally: bool) {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["source", "target"]).await;
        let target_path = temp_dir.path().join("target");
        fs::write(&target_path, b"old").await.unwrap();
        let from = b"source".as_slice().into();
        let to = b"target".as_slice().into();
        let source = fs.lookup(&root, &from).await.unwrap();
        let target = fs.lookup(&root, &to).await.unwrap();
        assert_eq!(fs.read(&source, 0, 64).await.unwrap().0, b"content"[..]);
        assert_eq!(fs.read(&target, 0, 64).await.unwrap().0, b"old"[..]);

        if remove_target_locally {
            fs::remove_file(target_path).await.unwrap();
        }
        fs.rename(&root, &from, &root, &to).await.unwrap();
        assert_eq!(fs.read(&source, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
        assert_eq!(fs.read(&target, 0, 64).await.unwrap().0, b"content"[..]);
    }

    #[tokio::test]
    async fn read_after_rename_parent_directory() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&[]).await;
        let parent = temp_dir.path().join("parent");
        fs::create_dir(&parent).await.unwrap();
        fs::write(parent.join("file"), b"nested").await.unwrap();
        let from = b"parent".as_slice().into();
        let to = b"renamed".as_slice().into();
        let name = b"file".as_slice().into();
        let dir = fs.lookup(&root, &from).await.unwrap();
        let old = fs.lookup(&dir, &name).await.unwrap();
        assert_eq!(fs.read(&old, 0, 64).await.unwrap().0, b"nested"[..]);

        fs.rename(&root, &from, &root, &to).await.unwrap();
        assert_eq!(fs.read(&old, 0, 64).await, Err(nfsstat3::NFS3ERR_NOENT));
        let dir = fs.lookup(&root, &to).await.unwrap();
        let new = fs.lookup(&dir, &name).await.unwrap();
        assert_eq!(fs.read(&new, 0, 64).await.unwrap().0, b"nested"[..]);
    }

    #[tokio::test]
    async fn cached_read_sees_writes_and_truncation() {
        let (_temp_dir, fs, root) = create_test_fs_with_files(&["file"]).await;
        let name = b"file".as_slice().into();
        let handle = fs.lookup(&root, &name).await.unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await.unwrap().0, b"content"[..]);

        let data = Bytes::from_static(b"updated!");
        fs.write(&handle, 0, data.clone(), stable_how::FILE_SYNC)
            .await
            .unwrap();
        assert_eq!(fs.read(&handle, 0, 64).await, Ok((data, true)));
        fs.setattr(
            &handle,
            sattr3 {
                size: set_size3::Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            fs.read(&handle, 0, 64).await,
            Ok((Bytes::from_static(b"up"), true))
        );
    }

    #[tokio::test]
    async fn write_reports_file_sync_for_every_requested_stability() {
        let (temp_dir, fs, root) = create_test_fs_with_files(&["file.txt"]).await;
        let file = fs
            .lookup(&root, &b"file.txt".as_slice().into())
            .await
            .expect("look up test file");

        for (stable, data) in [
            (stable_how::UNSTABLE, b"first!!"),
            (stable_how::DATA_SYNC, b"second!"),
            (stable_how::FILE_SYNC, b"third!!"),
        ] {
            let (_, committed) = fs
                .write(&file, 1, Bytes::from_static(data), stable)
                .await
                .expect("write test file");
            assert_eq!(committed, stable_how::FILE_SYNC, "requested {stable:?}");
            let content = fs::read(temp_dir.path().join("file.txt"))
                .await
                .expect("read test file");
            assert_eq!(&content[..1], b"c");
            assert_eq!(&content[1..], data);
        }
    }

    #[tokio::test]
    async fn readdir_resumes_before_read_ahead_entry() {
        let (_temp_dir, fs, root) = create_test_fs_with_files(&["first", "second"]).await;
        let mut iter = fs.readdir(&root, 0).await.unwrap();
        let NextResult::Ok(first) = iter.next().await else {
            panic!("expected first entry");
        };
        let NextResult::Ok(read_ahead) = iter.next().await else {
            panic!("expected read-ahead entry");
        };
        drop(iter);

        // Opening either continuation without polling must not invalidate the other.
        drop(fs.readdir(&root, read_ahead.cookie).await.unwrap());
        drop(fs.readdir(&root, first.cookie).await.unwrap());
        let mut rejected_again = fs.readdir(&root, first.cookie).await.unwrap();
        let NextResult::Ok(entry) = rejected_again.next().await else {
            panic!("expected replayed entry");
        };
        assert_eq!(entry, read_ahead);
        drop(rejected_again);

        let mut resumed = fs.readdir(&root, first.cookie).await.unwrap();
        let NextResult::Ok(entry) = resumed.next().await else {
            panic!("expected replayed entry");
        };
        assert_eq!(entry, read_ahead);
        assert!(matches!(resumed.next().await, NextResult::Eof));
        drop(resumed);
        assert!(matches!(
            fs.readdir(&root, entry.cookie).await,
            Err(nfsstat3::NFS3ERR_BAD_COOKIE)
        ));
    }

    #[tokio::test]
    async fn readdirplus_resumes_before_read_ahead_entry() {
        let (_temp_dir, fs, root) = create_test_fs_with_files(&["first", "second", "third"]).await;
        let mut iter = fs.readdirplus(&root, 0).await.unwrap();
        let NextResult::Ok(first) = iter.next().await else {
            panic!("expected first entry");
        };
        let NextResult::Ok(read_ahead) = iter.next().await else {
            panic!("expected read-ahead entry");
        };
        drop(iter);

        // Dropping an unpolled continuation must also preserve the read-ahead entry.
        drop(fs.readdirplus(&root, first.cookie).await.unwrap());
        let mut resumed = fs.readdirplus(&root, first.cookie).await.unwrap();
        let NextResult::Ok(entry) = resumed.next().await else {
            panic!("expected replayed entry");
        };
        assert_eq!(entry.cookie, read_ahead.cookie);
        assert_eq!(entry.name, read_ahead.name);
        assert_eq!(entry.name_handle, read_ahead.name_handle);
        assert_eq!(
            entry.name_attributes.unwrap().fileid,
            read_ahead.name_attributes.unwrap().fileid
        );

        drop(resumed);
        drop(fs.readdirplus(&root, entry.cookie).await.unwrap());
        let mut tail = fs.readdirplus(&root, entry.cookie).await.unwrap();
        assert!(matches!(tail.next().await, NextResult::Ok(_)));
        assert!(matches!(tail.next().await, NextResult::Eof));
    }

    #[tokio::test]
    async fn readdir_skips_pending_replay_when_resuming_at_latest_cookie() {
        let (_temp_dir, fs, root) = create_test_fs_with_files(&["first", "second"]).await;
        let mut iter = fs.readdir(&root, 0).await.unwrap();
        let NextResult::Ok(first) = iter.next().await else {
            panic!("expected first entry");
        };
        let NextResult::Ok(last) = iter.next().await else {
            panic!("expected last entry");
        };
        drop(iter);

        drop(fs.readdirplus(&root, first.cookie).await.unwrap());
        let mut resumed = fs.readdir(&root, last.cookie).await.unwrap();
        assert!(matches!(resumed.next().await, NextResult::Eof));
    }

    #[tokio::test]
    async fn readdir_discards_cursor_after_entry_lookup_error() {
        let (dir, fs, root) = create_test_fs_with_files(&["first", "second"]).await;
        let mut iter = fs.readdir(&root, 0).await.unwrap();
        let NextResult::Ok(first) = iter.next().await else {
            panic!("expected first entry");
        };
        drop(iter);

        // Use an unknown parent so the next entry's handle lookup fails.
        let cursor = fs.iterator_cache.take(root, first.cookie).unwrap();
        let unknown = FileHandleU64::new(u64::MAX);
        let mut iter = CachedIterator::new(&fs, unknown, dir.path().into(), cursor, first.cookie);
        assert!(matches!(
            ReadDirIterator::next(&mut iter).await,
            NextResult::Err(nfsstat3::NFS3ERR_BADHANDLE)
        ));
        drop(iter);
        assert!(fs.iterator_cache.take(unknown, first.cookie).is_none());
    }

    #[tokio::test]
    async fn test_cookie_validation_in_readdir() {
        let (_temp_dir, fs, root_handle) =
            create_test_fs_with_files(&["file1.txt", "file2.txt", "file3.txt"]).await;

        let mut iter1 = fs
            .readdir(&root_handle, 0)
            .await
            .expect("failed to create iterator");

        let mut entries = Vec::new();
        loop {
            match iter1.next().await {
                NextResult::Ok(entry) => {
                    entries.push(entry);
                }
                NextResult::Eof => break,
                NextResult::Err(e) => panic!("Unexpected error: {e}"),
            }
        }

        assert!(!entries.is_empty(), "Should have at least some entries");

        if entries.len() > 1 {
            let cookie_from_consumed_iter = entries[0].cookie;
            assert!(
                fs.readdir(&root_handle, cookie_from_consumed_iter)
                    .await
                    .is_err(),
                "Should fail with BAD_COOKIE for consumed iterator cookie"
            );
        }

        let mut iter_partial = fs
            .readdir(&root_handle, 0)
            .await
            .expect("failed to create iterator");
        let first_entry = match iter_partial.next().await {
            NextResult::Ok(entry) => entry,
            NextResult::Eof => panic!("Expected at least one entry"),
            NextResult::Err(e) => panic!("Unexpected error: {e}"),
        };

        let resume_cookie = first_entry.cookie;
        drop(iter_partial);

        let mut iter2 = fs
            .readdir(&root_handle, resume_cookie)
            .await
            .expect("Should succeed with cached cookie");
        match iter2.next().await {
            NextResult::Ok(_) | NextResult::Eof => {}
            NextResult::Err(e) => panic!("Should not fail with cached cookie: {e}"),
        }

        let invalid_cookie = 999_999;
        assert!(
            fs.readdir(&root_handle, invalid_cookie).await.is_err(),
            "Should fail with BAD_COOKIE for invalid cookie"
        );
    }

    #[tokio::test]
    async fn test_streaming_iteration() {
        let (_temp_dir, fs, root_handle) = create_test_fs_with_files(&[
            "stream_file1.txt",
            "stream_file2.txt",
            "stream_file3.txt",
        ])
        .await;

        let mut iter = fs
            .readdir(&root_handle, 0)
            .await
            .expect("failed to create iterator");
        let mut entries = Vec::new();

        loop {
            match iter.next().await {
                NextResult::Ok(entry) => entries.push(entry.name.clone()),
                NextResult::Eof => break,
                NextResult::Err(e) => panic!("Unexpected error during streaming: {e}"),
            }
        }

        assert!(!entries.is_empty(), "Should have streamed some entries");

        let mut iter2 = fs
            .readdir(&root_handle, 0)
            .await
            .expect("failed to create iterator");
        let mut entries2 = Vec::new();

        loop {
            match iter2.next().await {
                NextResult::Ok(entry) => entries2.push(entry.name.clone()),
                NextResult::Eof => break,
                NextResult::Err(e) => panic!("Unexpected error during streaming: {e}"),
            }
        }

        assert_eq!(entries, entries2, "Results should be consistent");
    }

    #[tokio::test]
    async fn test_cookie_uniqueness() {
        let (_temp_dir, fs, root_handle) =
            create_test_fs_with_files(&["unique_file1.txt", "unique_file2.txt"]).await;

        let mut all_cookies = std::collections::HashSet::new();

        for _ in 0..3 {
            let mut iter = fs
                .readdir(&root_handle, 0)
                .await
                .expect("failed to create iterator");

            loop {
                match iter.next().await {
                    NextResult::Ok(entry) => {
                        assert_ne!(entry.cookie, 0, "zero restarts a listing");
                        assert!(
                            all_cookies.insert(entry.cookie),
                            "Cookie {:#018x} is not unique! Already seen in previous iterator.",
                            entry.cookie
                        );
                    }
                    NextResult::Eof => break,
                    NextResult::Err(e) => panic!("Unexpected error: {e}"),
                }
            }
        }

        assert_eq!(all_cookies.len(), 6);
    }
}
