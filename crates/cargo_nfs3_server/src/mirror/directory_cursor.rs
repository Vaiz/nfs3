use std::collections::VecDeque;
use std::fs::{self, DirEntry as FsDirEntry, Metadata, ReadDir};
use std::io::{self, ErrorKind};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use nfs3_server::vfs::DirEntry;
use tokio::task::spawn_blocking;
use tracing::{debug, warn};

use super::symbols_cache::EntryNameBuf;
use crate::string_ext::IntoOsString;

const BATCH_SIZE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListingMode {
    NamesOnly,
    WithMetadata,
}

#[derive(Debug)]
pub(super) struct ListedEntry {
    pub(super) entry: DirEntry,
    pub(super) metadata: Option<Metadata>,
}

#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "Boxing successful steps would allocate per directory entry"
)]
pub(super) enum CursorStep {
    Entry {
        cursor: DirectoryCursor,
        entry: ListedEntry,
    },
    Eof,
}

#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "Windows ReadDir is large; keeping it inline avoids allocating a box per open"
)]
enum StreamState {
    Open(ReadDir),
    Eof,
    Error(io::Error),
}

#[derive(Debug)]
enum LastState {
    None,
    Yielded(LastEntry),
    Replay(LastEntry),
}

impl LastState {
    const fn entry(&self) -> Option<&LastEntry> {
        match self {
            Self::None => None,
            Self::Yielded(entry) | Self::Replay(entry) => Some(entry),
        }
    }
}

#[derive(Debug)]
enum CachedMetadata {
    Unfetched,
    Fetched(Option<Metadata>),
}

impl CachedMetadata {
    fn fetch(result: io::Result<Metadata>, path: impl FnOnce() -> PathBuf) -> Self {
        Self::Fetched(
            result
                .inspect_err(|error| {
                    debug!(path = %path().display(), %error, "failed to get directory entry metadata");
                })
                .ok(),
        )
    }

    fn refresh(&mut self, dir_path: &Path, name: impl AsRef<Path>) {
        if matches!(self, Self::Unfetched) {
            let path = dir_path.join(name);
            *self = Self::fetch(fs::symlink_metadata(&path), || path);
        }
    }
}

#[derive(Debug)]
struct BufferedEntry {
    name: EntryNameBuf,
    metadata: CachedMetadata,
}

#[derive(Debug)]
struct LastEntry {
    before_cookie: u64,
    entry: DirEntry,
    metadata: CachedMetadata,
}

impl LastEntry {
    fn listed(&self) -> ListedEntry {
        let metadata = match &self.metadata {
            CachedMetadata::Unfetched => None,
            CachedMetadata::Fetched(metadata) => metadata.clone(),
        };
        ListedEntry {
            entry: self.entry.clone(),
            metadata,
        }
    }
}

#[derive(Debug)]
pub(super) struct DirectoryCursor {
    dir_path: Arc<Path>,
    buffered: VecDeque<BufferedEntry>,
    stream: StreamState,
    last: LastState,
}

impl DirectoryCursor {
    pub(super) async fn open(path: &Path, mode: ListingMode) -> io::Result<Self> {
        let dir_path = Arc::from(path);
        spawn_blocking(move || {
            if !fs::symlink_metadata(&dir_path)?.is_dir() {
                return Err(io::Error::from(ErrorKind::NotADirectory));
            }
            let stream = fs::read_dir(&dir_path)?;
            let mut cursor = Self {
                dir_path,
                buffered: VecDeque::new(),
                stream: StreamState::Eof,
                last: LastState::None,
            };
            cursor.fill_batch(stream, mode);
            Ok(cursor)
        })
        .await?
    }

    /// Advances the cursor by value so cancellation during a blocking refill
    /// cannot leave a truncated cursor behind after moving its `ReadDir`.
    pub(super) async fn next(
        mut self,
        mode: ListingMode,
        make_entry: impl FnOnce(EntryNameBuf) -> DirEntry + Send,
    ) -> io::Result<CursorStep> {
        if !matches!(self.last, LastState::Replay(_)) && self.buffered.is_empty() {
            match mem::replace(&mut self.stream, StreamState::Eof) {
                StreamState::Open(stream) => {
                    self = spawn_blocking(move || {
                        self.fill_batch(stream, mode);
                        self
                    })
                    .await?;
                }
                StreamState::Eof => return Ok(CursorStep::Eof),
                StreamState::Error(error) => return Err(error),
            }
        }

        if mode == ListingMode::WithMetadata && self.needs_metadata() {
            self = spawn_blocking(move || {
                self.refresh_metadata();
                self
            })
            .await?;
        }

        let last = match mem::replace(&mut self.last, LastState::None) {
            LastState::Replay(last) => last,
            previous => {
                let Some(BufferedEntry { name, metadata }) = self.buffered.pop_front() else {
                    return match self.stream {
                        StreamState::Error(error) => Err(error),
                        StreamState::Eof => Ok(CursorStep::Eof),
                        StreamState::Open(_) => unreachable!("an open stream filled the batch"),
                    };
                };
                LastEntry {
                    before_cookie: previous.entry().map_or(0, |last| last.entry.cookie),
                    entry: make_entry(name),
                    metadata,
                }
            }
        };
        let entry = last.listed();
        self.last = LastState::Yielded(last);
        Ok(CursorStep::Entry {
            cursor: self,
            entry,
        })
    }

    pub(super) fn accepts(&self, cookie: u64) -> bool {
        self.last
            .entry()
            .is_some_and(|last| cookie == last.before_cookie || cookie == last.entry.cookie)
    }

    pub(super) fn resume_at(&mut self, cookie: u64) {
        self.last = match mem::replace(&mut self.last, LastState::None) {
            LastState::None => LastState::None,
            LastState::Yielded(last) | LastState::Replay(last) => {
                if cookie == last.before_cookie {
                    LastState::Replay(last)
                } else {
                    LastState::Yielded(last)
                }
            }
        };
    }

    pub(super) fn into_resumable(mut self) -> Option<Self> {
        match &mut self.last {
            LastState::None => return None,
            LastState::Yielded(last) | LastState::Replay(last) => {
                last.metadata = CachedMetadata::Unfetched;
            }
        }
        for entry in &mut self.buffered {
            entry.metadata = CachedMetadata::Unfetched;
        }
        Some(self)
    }

    fn fill_batch(&mut self, mut stream: ReadDir, mode: ListingMode) {
        while self.buffered.len() < BATCH_SIZE {
            let entry = match stream.next() {
                Some(Ok(entry)) => entry,
                Some(Err(error)) => {
                    self.stream = StreamState::Error(error);
                    return;
                }
                None => return,
            };
            let name = match EntryNameBuf::try_from(entry.file_name()) {
                Ok(name) => name,
                Err(name) => {
                    warn!(
                        name = %name.display(),
                        directory = %self.dir_path.display(),
                        "skipping invalid directory entry name"
                    );
                    continue;
                }
            };
            let metadata = match mode {
                ListingMode::NamesOnly => CachedMetadata::Unfetched,
                ListingMode::WithMetadata => {
                    CachedMetadata::fetch(entry_metadata(&entry), || entry.path())
                }
            };
            self.buffered.push_back(BufferedEntry { name, metadata });
        }
        self.stream = StreamState::Open(stream);
    }

    fn needs_metadata(&self) -> bool {
        match &self.last {
            LastState::Replay(last) => matches!(last.metadata, CachedMetadata::Unfetched),
            LastState::None | LastState::Yielded(_) => self
                .buffered
                .front()
                .is_some_and(|entry| matches!(entry.metadata, CachedMetadata::Unfetched)),
        }
    }

    fn refresh_metadata(&mut self) {
        if let LastState::Replay(last) = &mut self.last {
            last.metadata
                .refresh(&self.dir_path, last.entry.name.as_os_str());
        }
        for entry in &mut self.buffered {
            entry
                .metadata
                .refresh(&self.dir_path, entry.name.as_entry_name());
        }
    }
}

#[cfg(unix)]
fn entry_metadata(entry: &FsDirEntry) -> io::Result<Metadata> {
    entry.metadata()
}

#[cfg(not(unix))]
fn entry_metadata(entry: &FsDirEntry) -> io::Result<Metadata> {
    // Windows enumeration data can be stale while a write handle remains open.
    fs::symlink_metadata(entry.path())
}
