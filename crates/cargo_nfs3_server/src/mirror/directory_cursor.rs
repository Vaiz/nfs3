use nfs3_server::vfs::DirEntry;
use tokio::fs::ReadDir;

#[derive(Debug)]
pub(super) struct DirectoryCursor {
    pub(super) stream: ReadDir,
    /// The cookie before the last entry read, and that entry. A bounded
    /// response may have stopped on either side of it.
    pub(super) last: Option<(u64, DirEntry)>,
}

impl DirectoryCursor {
    pub(super) const fn new(stream: ReadDir) -> Self {
        Self { stream, last: None }
    }

    pub(super) fn accepts(&self, cookie: u64) -> bool {
        self.last
            .as_ref()
            .is_some_and(|(before, entry)| cookie == *before || cookie == entry.cookie)
    }
}
