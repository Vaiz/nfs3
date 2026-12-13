use std::path::Path;

use nfs3_server::vfs::DirEntry;
use tempfile::tempdir;
use tokio::time::{sleep, timeout};

use super::*;
use crate::mirror::directory_cursor::{CursorStep, ListingMode};
use crate::string_ext::FromOsString;

const FIRST_DIR: FileHandleU64 = FileHandleU64::new(1);
const SECOND_DIR: FileHandleU64 = FileHandleU64::new(2);

fn cache_with_limits(retention: Duration, per_dir: usize, total: usize) -> IteratorCache {
    IteratorCache::with_limits(
        retention,
        NonZeroUsize::new(per_dir).expect("nonzero directory limit"),
        NonZeroUsize::new(total).expect("nonzero total limit"),
    )
}

async fn cache_cursor(cache: &IteratorCache, path: &Path, dir: FileHandleU64) -> u64 {
    let cursor = DirectoryCursor::open(path, ListingMode::NamesOnly)
        .await
        .expect("open directory");
    let cookie = cache.next_cookie();
    let CursorStep::Entry { cursor, .. } = cursor
        .next(ListingMode::NamesOnly, |name| DirEntry {
            fileid: 1,
            name: FromOsString::from_os_string(name.into_os_string()),
            cookie,
        })
        .await
        .expect("read directory")
    else {
        panic!("expected directory entry");
    };
    cache.put(dir, cursor.into_resumable().expect("resumable cursor"));
    cookie
}

fn age_oldest(cache: &IteratorCache) {
    let mut state = cache.state.lock().expect("lock is poisoned");
    state.idle.front_mut().expect("cached cursor").cached_at -= cache.retention * 2;
}

#[tokio::test]
async fn directory_limit_evicts_only_oldest_cursor_for_that_directory() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("file"), []).unwrap();
    let cache = cache_with_limits(RETENTION, 2, 4);

    let other = cache_cursor(&cache, dir.path(), SECOND_DIR).await;
    let oldest = cache_cursor(&cache, dir.path(), FIRST_DIR).await;
    let middle = cache_cursor(&cache, dir.path(), FIRST_DIR).await;
    let latest = cache_cursor(&cache, dir.path(), FIRST_DIR).await;

    assert!(cache.take(FIRST_DIR, oldest).is_none());
    assert!(cache.take(FIRST_DIR, middle).is_some());
    assert!(cache.take(FIRST_DIR, latest).is_some());
    assert!(cache.take(SECOND_DIR, other).is_some());
}

#[tokio::test]
async fn global_limit_evicts_oldest_across_directories() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("file"), []).unwrap();
    let cache = cache_with_limits(RETENTION, 2, 2);

    let oldest = cache_cursor(&cache, dir.path(), FIRST_DIR).await;
    let middle = cache_cursor(&cache, dir.path(), SECOND_DIR).await;
    let latest = cache_cursor(&cache, dir.path(), SECOND_DIR).await;

    assert!(cache.take(FIRST_DIR, oldest).is_none());
    assert!(cache.take(SECOND_DIR, middle).is_some());
    assert!(cache.take(SECOND_DIR, latest).is_some());
}

#[tokio::test]
async fn take_purges_expired_cursors_and_keeps_fresh_ones() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("file"), []).unwrap();
    let cache = cache_with_limits(RETENTION, 2, 2);

    let expired = cache_cursor(&cache, dir.path(), FIRST_DIR).await;
    let fresh = cache_cursor(&cache, dir.path(), SECOND_DIR).await;
    age_oldest(&cache);
    assert!(cache.take(FIRST_DIR, expired).is_none());
    assert_eq!(cache.state.lock().unwrap().idle.len(), 1);
    assert!(cache.take(SECOND_DIR, fresh).is_some());
}

#[tokio::test]
async fn reaper_purges_expired_cursors_without_cache_access() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("file"), []).unwrap();
    let cache = cache_with_limits(Duration::from_millis(20), 2, 2);

    let expired = cache_cursor(&cache, dir.path(), FIRST_DIR).await;
    age_oldest(&cache);
    timeout(Duration::from_secs(2), async {
        while !cache.state.lock().unwrap().idle.is_empty() {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("background reaper did not remove expired cursor");
    assert!(cache.take(FIRST_DIR, expired).is_none());
}
