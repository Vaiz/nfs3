use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nfs3_server::vfs::FileHandleU64;

use super::DirectoryCursor;

#[cfg(test)]
mod tests;

const RETENTION: Duration = Duration::from_secs(60);
const MAX_PER_DIRECTORY: NonZeroUsize = NonZeroUsize::new(20).expect("nonzero");
const MAX_TOTAL: NonZeroUsize = NonZeroUsize::new(256).expect("nonzero");

#[derive(Debug)]
struct IdleCursor {
    cached_at: Instant,
    dir: FileHandleU64,
    cursor: DirectoryCursor,
}

#[derive(Debug, Default)]
struct CacheState {
    idle: VecDeque<IdleCursor>,
}

impl CacheState {
    fn drain_expired(&mut self, now: Instant, retention: Duration, removed: &mut Vec<IdleCursor>) {
        let expired = self
            .idle
            .partition_point(|entry| now.saturating_duration_since(entry.cached_at) > retention);
        removed.extend(self.idle.drain(..expired));
    }
}

#[derive(Debug)]
pub(super) struct IteratorCache {
    state: Arc<Mutex<CacheState>>,
    next_cookie: AtomicU64,
    retention: Duration,
    max_per_directory: NonZeroUsize,
    max_total: NonZeroUsize,
}

impl IteratorCache {
    pub(super) fn new() -> Self {
        Self::with_limits(RETENTION, MAX_PER_DIRECTORY, MAX_TOTAL)
    }

    fn with_limits(
        retention: Duration,
        max_per_directory: NonZeroUsize,
        max_total: NonZeroUsize,
    ) -> Self {
        let state: Arc<Mutex<CacheState>> = Arc::default();
        let weak = Arc::downgrade(&state);
        let interval = (retention / 2).max(Duration::from_millis(1));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(state) = weak.upgrade() else { break };
                let mut removed = Vec::new();
                {
                    let mut state = state.lock().expect("lock is poisoned");
                    state.drain_expired(Instant::now(), retention, &mut removed);
                }
            }
        });
        Self {
            state,
            next_cookie: AtomicU64::new(1),
            retention,
            max_per_directory,
            max_total,
        }
    }

    pub(super) fn next_cookie(&self) -> u64 {
        // Starts at 1; wraparound takes over 584,000 years at a million cookies per second.
        self.next_cookie.fetch_add(1, Ordering::Relaxed)
    }

    pub(super) fn take(&self, dir: FileHandleU64, cookie: u64) -> Option<DirectoryCursor> {
        let mut removed = Vec::new();
        let found = {
            let mut state = self.state.lock().expect("lock is poisoned");
            state.drain_expired(Instant::now(), self.retention, &mut removed);
            let found = state.idle.iter().enumerate().find_map(|(index, entry)| {
                if entry.dir != dir {
                    return None;
                }
                entry
                    .cursor
                    .resume_point(cookie)
                    .map(|point| (index, point))
            });
            found.and_then(|(index, point)| {
                state.idle.remove(index).map(|entry| (entry.cursor, point))
            })
        };
        drop(removed);
        let (mut cursor, point) = found?;
        cursor.resume(point);
        Some(cursor)
    }

    pub(super) fn put(&self, dir: FileHandleU64, cursor: DirectoryCursor) {
        let mut removed = Vec::new();
        {
            let mut state = self.state.lock().expect("lock is poisoned");
            let now = Instant::now();
            state.drain_expired(now, self.retention, &mut removed);
            let mut same_dir = state
                .idle
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.dir == dir);
            if let Some((oldest, _)) = same_dir.next()
                && same_dir.count() + 1 == self.max_per_directory.get()
            {
                removed.extend(state.idle.remove(oldest));
            }
            if state.idle.len() == self.max_total.get() {
                removed.extend(state.idle.pop_front());
            }
            state.idle.push_back(IdleCursor {
                cached_at: now,
                dir,
                cursor,
            });
        }
    }
}
