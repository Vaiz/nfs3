use std::time::Instant;

use nfs3_server::vfs::DirEntry;
use tokio::fs::ReadDir;

/// Cache entry for iterator state with the actual `ReadDir` object
#[derive(Debug)]
pub(crate) struct CachedIteratorInfo {
    position: IteratorPosition,
    pub(super) cached_at: Instant,
    pub(crate) read_dir: ReadDir,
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

    pub(super) const fn accepts(&self, cookie: u64) -> bool {
        self.position.accepts(cookie)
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
