use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, DirEntry as FsDirEntry, Metadata, ReadDir};
use std::io::{self, ErrorKind};
use std::mem;
use std::path::{Path, PathBuf};

use tokio::task::spawn_blocking;
use tracing::{debug, warn};

use super::symbols_cache::{EntryName, EntryNameBuf};

const BATCH_SIZE: usize = 64;
const METADATA_BATCH_SIZE: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListingMode {
    NamesOnly,
    WithMetadata,
}

#[derive(Debug)]
pub(super) struct EntryIdentity {
    pub(super) fileid: u64,
    pub(super) cookie: u64,
}

#[derive(Debug)]
pub(super) struct ListedEntry {
    pub(super) fileid: u64,
    pub(super) name: OsString,
    pub(super) cookie: u64,
    pub(super) metadata: Option<Metadata>,
}

/// A yielded entry with its advanced cursor, or the end of the listing.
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
#[cfg_attr(
    windows,
    expect(
        clippy::large_enum_variant,
        reason = "Windows ReadDir is large; keeping it inline avoids allocating a box per open"
    )
)]
enum StreamState {
    Open(ReadDir),
    Eof,
    Error(io::Error),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum ResumePoint {
    Replay,
    After,
}

#[derive(Debug)]
enum LastState {
    None,
    Yielded(LastEntry),
    Replay {
        entry: LastEntry,
        metadata: CachedMetadata,
    },
}

impl LastState {
    const fn entry(&self) -> Option<&LastEntry> {
        match self {
            Self::None => None,
            Self::Yielded(entry) | Self::Replay { entry, .. } => Some(entry),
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

    fn from_path(dir_path: &Path, name: EntryName<'_>) -> Self {
        let path = dir_path.join(name);
        Self::fetch(fs::symlink_metadata(&path), || path)
    }

    const fn into_metadata(self) -> Option<Metadata> {
        match self {
            Self::Unfetched => None,
            Self::Fetched(metadata) => metadata,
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
    fileid: u64,
    name: EntryNameBuf,
    cookie: u64,
}

#[derive(Debug)]
pub(super) struct DirectoryCursor {
    dir_path: Box<Path>,
    buffered: VecDeque<BufferedEntry>,
    stream: StreamState,
    last: LastState,
}

impl DirectoryCursor {
    /// Validates and opens a directory, then prefetches its first batch.
    pub(super) async fn open(path: &Path, mode: ListingMode) -> io::Result<Self> {
        let dir_path = Box::from(path);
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
            cursor.stream = cursor.fill_batch(stream, mode);
            Ok(cursor)
        })
        .await?
    }

    /// Yields the next entry, allocating an identity only for a new entry.
    /// Consumes the cursor so cancellation cannot leave a truncated listing
    /// behind after its `ReadDir` moves to a blocking worker.
    pub(super) async fn next(
        mut self,
        mode: ListingMode,
        make_id: impl FnOnce(EntryName<'_>) -> EntryIdentity + Send,
    ) -> io::Result<CursorStep> {
        if !matches!(self.last, LastState::Replay { .. }) && self.buffered.is_empty() {
            match mem::replace(&mut self.stream, StreamState::Eof) {
                StreamState::Open(stream) => {
                    self = spawn_blocking(move || {
                        self.stream = self.fill_batch(stream, mode);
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

        let (last, metadata) = match mem::replace(&mut self.last, LastState::None) {
            LastState::Replay { entry, metadata } => (entry, metadata),
            previous => {
                let Some(BufferedEntry { name, metadata }) = self.buffered.pop_front() else {
                    return match self.stream {
                        StreamState::Error(error) => Err(error),
                        StreamState::Eof | StreamState::Open(_) => Ok(CursorStep::Eof),
                    };
                };
                let EntryIdentity { fileid, cookie } = make_id(name.as_entry_name());
                (
                    LastEntry {
                        before_cookie: previous.entry().map_or(0, |last| last.cookie),
                        fileid,
                        name,
                        cookie,
                    },
                    metadata,
                )
            }
        };
        let entry = ListedEntry {
            fileid: last.fileid,
            name: last.name.clone().into_os_string(),
            cookie: last.cookie,
            metadata: metadata.into_metadata(),
        };
        self.last = LastState::Yielded(last);
        Ok(CursorStep::Entry {
            cursor: self,
            entry,
        })
    }

    /// Resolves a cookie against the last yielded entry and its predecessor.
    pub(super) fn resume_point(&self, cookie: u64) -> Option<ResumePoint> {
        let last = self.last.entry()?;
        if cookie == last.before_cookie {
            Some(ResumePoint::Replay)
        } else if cookie == last.cookie {
            Some(ResumePoint::After)
        } else {
            None
        }
    }

    /// Positions this cursor at a resume point resolved from its own last entry.
    pub(super) fn resume(&mut self, point: ResumePoint) {
        self.last = match mem::replace(&mut self.last, LastState::None) {
            LastState::None => LastState::None,
            LastState::Yielded(entry) | LastState::Replay { entry, .. } => match point {
                ResumePoint::Replay => LastState::Replay {
                    entry,
                    metadata: CachedMetadata::Unfetched,
                },
                ResumePoint::After => LastState::Yielded(entry),
            },
        };
    }

    /// Keeps yielded positions (even at stream EOF) but discards cached
    /// metadata so a resumed `READDIRPLUS` fetches fresh attributes.
    pub(super) fn into_resumable(mut self) -> Option<Self> {
        match &mut self.last {
            LastState::None => return None,
            LastState::Replay { metadata, .. } => *metadata = CachedMetadata::Unfetched,
            LastState::Yielded(_) => {}
        }
        for entry in &mut self.buffered {
            if matches!(entry.metadata, CachedMetadata::Unfetched) {
                break;
            }
            entry.metadata = CachedMetadata::Unfetched;
        }
        Some(self)
    }

    fn fill_batch(&mut self, mut stream: ReadDir, mode: ListingMode) -> StreamState {
        while self.buffered.len() < BATCH_SIZE {
            let entry = match stream.next() {
                Some(Ok(entry)) => entry,
                Some(Err(error)) => return StreamState::Error(error),
                None => return StreamState::Eof,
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
            let metadata =
                if mode == ListingMode::WithMetadata && self.buffered.len() < METADATA_BATCH_SIZE {
                    CachedMetadata::fetch(entry_metadata(&entry), || entry.path())
                } else {
                    CachedMetadata::Unfetched
                };
            self.buffered.push_back(BufferedEntry { name, metadata });
        }
        StreamState::Open(stream)
    }

    // Metadata is fetched as a contiguous prefix, so only the next entry matters.
    fn needs_metadata(&self) -> bool {
        match &self.last {
            LastState::Replay { metadata, .. } => matches!(metadata, CachedMetadata::Unfetched),
            LastState::None | LastState::Yielded(_) => self
                .buffered
                .front()
                .is_some_and(|entry| matches!(entry.metadata, CachedMetadata::Unfetched)),
        }
    }

    // Stat only a leading chunk of unfetched entries, including a pending replay.
    fn refresh_metadata(&mut self) {
        let mut budget = METADATA_BATCH_SIZE;
        if let LastState::Replay { entry, metadata } = &mut self.last {
            if matches!(metadata, CachedMetadata::Fetched(_)) {
                return;
            }
            *metadata = CachedMetadata::from_path(&self.dir_path, entry.name.as_entry_name());
            budget -= 1;
        }
        for entry in self.buffered.iter_mut().take(budget) {
            if matches!(entry.metadata, CachedMetadata::Fetched(_)) {
                break;
            }
            entry.metadata = CachedMetadata::from_path(&self.dir_path, entry.name.as_entry_name());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_metadata_prefix(cursor: &DirectoryCursor, fetched: usize) {
        assert!(cursor.buffered.len() > fetched);
        for (index, entry) in cursor.buffered.iter().enumerate() {
            assert_eq!(
                matches!(entry.metadata, CachedMetadata::Fetched(_)),
                index < fetched
            );
        }
    }

    #[tokio::test]
    async fn metadata_prefetch_and_replay_keep_a_bounded_prefix() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..70 {
            fs::write(dir.path().join(index.to_string()), []).unwrap();
        }
        let mode = ListingMode::WithMetadata;
        let mut cursor = DirectoryCursor::open(dir.path(), mode).await.unwrap();
        assert_eq!(cursor.buffered.len(), 64);
        assert_metadata_prefix(&cursor, 16);

        for cookie in 1..=2 {
            let CursorStep::Entry { cursor: next, .. } = cursor
                .next(mode, |_| EntryIdentity { fileid: 1, cookie })
                .await
                .unwrap()
            else {
                panic!("expected a new entry");
            };
            cursor = next;
        }
        let mut cursor = cursor.into_resumable().unwrap();
        assert_metadata_prefix(&cursor, 0);
        cursor.resume(cursor.resume_point(1).unwrap());
        let CursorStep::Entry { cursor, entry } = cursor
            .next(mode, |_| panic!("replay must keep its identity"))
            .await
            .unwrap()
        else {
            panic!("expected replayed entry");
        };
        assert_eq!(entry.cookie, 2);
        assert!(entry.metadata.is_some());
        assert_metadata_prefix(&cursor, 15);
    }
}
