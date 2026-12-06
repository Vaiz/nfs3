use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use nfs3_server::vfs::{DirEntry, FileHandleU64};
use tokio::fs::ReadDir;

/// Cache entry for iterator state with the actual `ReadDir` object
#[derive(Debug)]
pub(crate) struct CachedIteratorInfo {
    position: IteratorPosition,
    cached_at: Instant,
    pub(crate) read_dir: ReadDir,
}

#[derive(Debug)]
enum IteratorPosition {
    AtCookie(u64),
    /// The response may reject this yielded entry when its size limit is reached.
    AfterEntry {
        previous_cookie: u64,
        entry: DirEntry,
    },
    /// The directory cursor is already past this entry, but it must be yielded again.
    ReplayEntry {
        previous_cookie: u64,
        entry: DirEntry,
    },
}

impl IteratorPosition {
    const fn cookie(&self) -> u64 {
        match self {
            Self::AtCookie(cookie) => *cookie,
            Self::AfterEntry { entry, .. } => entry.cookie,
            Self::ReplayEntry {
                previous_cookie, ..
            } => *previous_cookie,
        }
    }

    const fn accepts(&self, cookie: u64) -> bool {
        match self {
            Self::AtCookie(current) => cookie == *current,
            Self::AfterEntry {
                previous_cookie,
                entry,
            }
            | Self::ReplayEntry {
                previous_cookie,
                entry,
            } => cookie == *previous_cookie || cookie == entry.cookie,
        }
    }
}

impl CachedIteratorInfo {
    pub(crate) fn new(read_dir: ReadDir, cookie: u64) -> Self {
        Self {
            position: IteratorPosition::AtCookie(cookie),
            cached_at: Instant::now(),
            read_dir,
        }
    }

    pub(crate) const fn cookie(&self) -> u64 {
        self.position.cookie()
    }

    pub(crate) fn resume(&mut self, cookie: u64) {
        let cookie = if cookie == 0 { self.cookie() } else { cookie };
        assert!(self.position.accepts(cookie), "uncached iterator position");
        match std::mem::replace(&mut self.position, IteratorPosition::AtCookie(cookie)) {
            IteratorPosition::AfterEntry {
                previous_cookie,
                entry,
            }
            | IteratorPosition::ReplayEntry {
                previous_cookie,
                entry,
            } if cookie == previous_cookie => {
                self.position = IteratorPosition::ReplayEntry {
                    previous_cookie,
                    entry,
                };
            }
            _ => {}
        }
    }

    pub(crate) fn replay_entry(&mut self) -> Option<DirEntry> {
        let cookie = self.cookie();
        match std::mem::replace(&mut self.position, IteratorPosition::AtCookie(cookie)) {
            IteratorPosition::ReplayEntry { entry, .. } => {
                self.record_entry(entry.clone());
                Some(entry)
            }
            position => {
                self.position = position;
                None
            }
        }
    }

    pub(crate) fn record_entry(&mut self, entry: DirEntry) {
        self.position = IteratorPosition::AfterEntry {
            previous_cookie: self.cookie(),
            entry,
        };
    }
}

/// Simple iterator cache that tracks valid iterator positions
#[derive(Debug)]
pub struct IteratorCache {
    retention_period: Duration,
    // Map from dir_id to vector of cached iterators
    cache: RwLock<HashMap<FileHandleU64, Vec<CachedIteratorInfo>>>,
    max_cached_per_dir: u16,
    /// Atomic counter for generating unique cookies
    cookie_counter: AtomicU32,
}

impl IteratorCache {
    /// Create a new iterator cache
    #[must_use]
    pub fn new(retention_period: Duration, max_cached_per_dir: u16) -> Self {
        Self {
            retention_period,
            cache: RwLock::new(HashMap::new()),
            max_cached_per_dir,
            cookie_counter: AtomicU32::new(0),
        }
    }

    /// Generates a unique base cookie for an iterator
    pub fn generate_base_cookie(&self) -> u64 {
        let counter = self.cookie_counter.fetch_add(1, Ordering::SeqCst);
        // Base uses upper 32 bits
        (u64::from(counter)) << 32
    }

    /// Check if an iterator position is cached and remove it if so
    pub(crate) fn pop_state(
        &self,
        dir_id: FileHandleU64,
        cookie: u64,
    ) -> Option<CachedIteratorInfo> {
        let mut cache = self.cache.write().expect("lock is poisoned");

        cache.get_mut(&dir_id).and_then(|iterators| {
            iterators
                .iter()
                .position(|info| info.position.accepts(cookie))
                .map(|index| iterators.swap_remove(index))
        })
    }

    /// Cache an iterator state with `ReadDir` object
    pub(crate) fn cache_state(
        &self,
        dir_id: FileHandleU64,
        mut info: CachedIteratorInfo,
        now: Instant,
    ) {
        let mut cache = self.cache.write().expect("lock is poisoned");

        info.cached_at = now;

        cache.entry(dir_id).or_default().push(info);
        self.trim_cache_for_dir(&mut cache, dir_id);
    }

    /// Clean up stale iterator states - should be called periodically
    pub fn cleanup(&self, now: Instant) {
        let mut cache = self.cache.write().expect("lock is poisoned");

        cache.retain(|_, iterators| {
            iterators.retain(|info| now - info.cached_at <= self.retention_period);
            !iterators.is_empty()
        });
    }

    /// Trim cache entries for a specific directory to respect limits
    fn trim_cache_for_dir(
        &self,
        cache: &mut HashMap<FileHandleU64, Vec<CachedIteratorInfo>>,
        dir_id: FileHandleU64,
    ) {
        if let Some(iterators) = cache.get_mut(&dir_id) {
            if iterators.len() > self.max_cached_per_dir as usize {
                iterators.sort_by_key(|info| info.cached_at);
                let to_keep = self.max_cached_per_dir as usize;
                iterators.drain(0..iterators.len() - to_keep);
            }
        }
    }
}

/// Cleaner for iterator cache - runs periodically to clean up stale iterator states
pub struct IteratorCacheCleaner {
    cache: std::sync::Arc<IteratorCache>,
    interval: Duration,
    stop: std::sync::Arc<tokio::sync::Notify>,
}

impl IteratorCacheCleaner {
    pub fn new(cache: std::sync::Arc<IteratorCache>, interval: Duration) -> Self {
        Self {
            cache,
            interval,
            stop: std::sync::Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Start the cleaner task
    pub fn start(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(self.interval);

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let now = Instant::now();
                        self.cache.cleanup(now);
                    }
                    () = self.stop.notified() => {
                        break;
                    }
                }
            }
        })
    }
}
