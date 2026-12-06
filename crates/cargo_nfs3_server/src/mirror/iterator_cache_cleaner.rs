use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use super::IteratorCache;

/// Cleaner for iterator cache - runs periodically to clean up stale iterator states
pub(crate) struct IteratorCacheCleaner {
    cache: Arc<IteratorCache>,
    interval: Duration,
    stop: Arc<Notify>,
}

impl IteratorCacheCleaner {
    pub(crate) fn new(cache: Arc<IteratorCache>, interval: Duration) -> Self {
        Self {
            cache,
            interval,
            stop: Arc::new(Notify::new()),
        }
    }

    /// Start the cleaner task
    pub(crate) fn start(self) -> tokio::task::JoinHandle<()> {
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
