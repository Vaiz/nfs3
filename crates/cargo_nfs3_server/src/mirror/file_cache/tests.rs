use std::pin::pin;
use std::task::{Context, Waker};

use tempfile::tempdir;

use super::*;

const HANDLE: FileHandleU64 = FileHandleU64::new(2);

#[tokio::test]
async fn cached_reads_preserve_offsets_and_eof() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"abcdef").unwrap();
    let cache = FileCache::default();

    assert_eq!(
        cache.read(HANDLE, || Ok(path), 1, 2).await,
        Ok((b"bc".to_vec(), false))
    );
    let resolve = || panic!("cache hit should not resolve the path");
    let (first, second) = tokio::join!(
        cache.read(HANDLE, resolve, 0, 3),
        cache.read(HANDLE, resolve, 4, 9),
    );
    assert_eq!(first, Ok((b"abc".to_vec(), false)));
    assert_eq!(second, Ok((b"ef".to_vec(), true)));
    assert_eq!(cache.read(HANDLE, resolve, 5, 0).await, Ok((vec![], false)));
    assert_eq!(cache.read(HANDLE, resolve, 6, 0).await, Ok((vec![], true)));
    assert_eq!(
        cache.read(HANDLE, resolve, u64::MAX, 1).await,
        Ok((vec![], true))
    );
}

#[tokio::test]
async fn failed_opens_and_path_resolution_do_not_populate_cache() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("file");
    let cache = FileCache::default();
    let error = cache.read(HANDLE, || Ok(dir.path().to_owned()), 0, 1).await;
    #[cfg(unix)]
    assert_eq!(error, Err(nfsstat3::NFS3ERR_ISDIR));
    #[cfg(not(unix))]
    error.unwrap_err();
    assert_eq!(
        cache
            .read(HANDLE, || Err(nfsstat3::NFS3ERR_BADHANDLE), 0, 1)
            .await,
        Err(nfsstat3::NFS3ERR_BADHANDLE)
    );
    assert_eq!(
        cache.read(HANDLE, || Ok(path.clone()), 0, 1).await,
        Err(nfsstat3::NFS3ERR_NOENT)
    );
    std::fs::write(&path, b"a").unwrap();
    assert_eq!(
        cache.read(HANDLE, || Ok(path), 0, 1).await,
        Ok((b"a".to_vec(), true))
    );
}

#[tokio::test]
async fn invalidation_forces_misses_but_preserves_sibling_directories() {
    let dir = tempdir().unwrap();
    let prefix = dir.path().join("dir");
    let nested = prefix.join("nested");
    let sibling = dir.path().join("dir2");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir(&sibling).unwrap();
    let cache = FileCache::default();
    let nested_handle = FileHandleU64::new(3);
    let sibling_handle = FileHandleU64::new(4);
    for (handle, parent) in [
        (HANDLE, &prefix),
        (nested_handle, &nested),
        (sibling_handle, &sibling),
    ] {
        let path = parent.join("file");
        std::fs::write(&path, b"a").unwrap();
        cache.read(handle, || Ok(path), 0, 1).await.unwrap();
    }

    #[cfg(windows)]
    let file = cache.cache.get(&nested_handle).await.unwrap();
    let guard = cache.lock_for_invalidation().await;
    guard.invalidate(HANDLE).await;
    assert!(cache.cache.get(&HANDLE).await.is_none());
    assert!(cache.cache.get(&nested_handle).await.is_some());

    guard.invalidate_dir(&prefix).await;
    assert!(cache.cache.get(&nested_handle).await.is_none());
    #[cfg(windows)]
    assert_eq!(file.read(0, 1).await, Ok(None));
    assert!(cache.cache.get(&sibling_handle).await.is_some());
}

#[tokio::test]
async fn invalidation_blocks_a_cache_miss_until_mutation_finishes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"a").unwrap();
    let cache = FileCache::default();
    let guard = cache.lock_for_invalidation().await;
    let mut read = pin!(cache.read(
        HANDLE,
        || {
            assert!(!path.exists(), "path resolved before mutation finished");
            Ok(path.clone())
        },
        0,
        1
    ));
    assert!(
        read.as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    std::fs::remove_file(&path).unwrap();
    drop(guard);
    assert_eq!(read.await, Err(nfsstat3::NFS3ERR_NOENT));
}

#[tokio::test]
async fn expired_entry_is_reopened() {
    let dir = tempdir().unwrap();
    let old = dir.path().join("old");
    let new = dir.path().join("new");
    std::fs::write(&old, b"a").unwrap();
    std::fs::write(&new, b"b").unwrap();
    let ttl = Duration::from_millis(20);
    let cache = FileCache::new(ttl, DEFAULT_MAX_CAPACITY);
    assert_eq!(
        cache.read(HANDLE, || Ok(old), 0, 1).await,
        Ok((b"a".to_vec(), true))
    );

    tokio::time::sleep(ttl).await;
    assert_eq!(
        cache.read(HANDLE, || Ok(new), 0, 1).await,
        Ok((b"b".to_vec(), true))
    );
}
