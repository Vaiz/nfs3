use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nfs3_server::vfs::FileHandleU64;

use super::DirectoryCursor;

const RETENTION: Duration = Duration::from_mins(1);
const MAX_PER_DIRECTORY: usize = 20;

type IdleCursors = VecDeque<(Instant, DirectoryCursor)>;

#[derive(Debug)]
pub(super) struct IteratorCache {
    idle: Mutex<HashMap<FileHandleU64, IdleCursors>>,
    next_cookie: AtomicU64,
}

impl IteratorCache {
    pub(super) fn new() -> Arc<Self> {
        let cache = Arc::new(Self {
            idle: Mutex::default(),
            next_cookie: AtomicU64::new(1),
        });
        let weak = Arc::downgrade(&cache);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(cache) = weak.upgrade() else { break };
                cache
                    .idle
                    .lock()
                    .expect("lock is poisoned")
                    .retain(|_, cursors| {
                        cursors.retain(|(at, _)| at.elapsed() <= RETENTION);
                        !cursors.is_empty()
                    });
            }
        });
        cache
    }

    pub(super) fn next_cookie(&self) -> u64 {
        loop {
            let cookie = self.next_cookie.fetch_add(1, Ordering::Relaxed);
            if cookie != 0 {
                return cookie;
            }
        }
    }

    pub(super) fn take(&self, dir: FileHandleU64, cookie: u64) -> Option<DirectoryCursor> {
        let mut idle = self.idle.lock().expect("lock is poisoned");
        let cursors = idle.get_mut(&dir)?;
        let i = cursors
            .iter()
            .position(|(at, cursor)| at.elapsed() <= RETENTION && cursor.accepts(cookie))?;
        cursors.remove(i).map(|(_, cursor)| cursor)
    }

    pub(super) fn put(&self, dir: FileHandleU64, cursor: DirectoryCursor) {
        let mut idle = self.idle.lock().expect("lock is poisoned");
        let cursors = idle.entry(dir).or_default();
        if cursors.len() == MAX_PER_DIRECTORY {
            cursors.pop_front();
        }
        cursors.push_back((Instant::now(), cursor));
    }
}
