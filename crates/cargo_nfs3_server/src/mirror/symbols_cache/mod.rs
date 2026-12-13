#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use intaglio::Symbol;
use intaglio::osstr::SymbolTable;
use nfs3_server::vfs::FileHandleU64;

use crate::threshold_logger::ThresholdLogger;

/// An entry name validated as a single path component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EntryName<'a>(&'a OsStr);

impl<'a> EntryName<'a> {
    pub(super) fn new(name: &'a OsStr) -> Option<Self> {
        let bytes = name.as_encoded_bytes();
        if matches!(bytes, b"" | b"." | b"..")
            || bytes.iter().any(|&b| matches!(b, b'/' | 0))
            || !is_valid_platform_name(bytes)
        {
            return None;
        }
        Some(Self(name))
    }
}

impl AsRef<OsStr> for EntryName<'_> {
    fn as_ref(&self) -> &OsStr {
        self.0
    }
}

impl AsRef<Path> for EntryName<'_> {
    fn as_ref(&self) -> &Path {
        Path::new(self.0)
    }
}

/// An owned name already validated as a single path component.
#[derive(Debug, Clone)]
pub(super) struct EntryNameBuf(OsString);

impl EntryNameBuf {
    pub(super) fn as_entry_name(&self) -> EntryName<'_> {
        EntryName(self.0.as_os_str())
    }

    pub(super) fn into_os_string(self) -> OsString {
        self.0
    }
}

impl TryFrom<OsString> for EntryNameBuf {
    type Error = OsString;

    fn try_from(name: OsString) -> Result<Self, Self::Error> {
        if EntryName::new(&name).is_some() {
            Ok(Self(name))
        } else {
            Err(name)
        }
    }
}

#[cfg(windows)]
use is_valid_windows_name as is_valid_platform_name;

#[cfg(not(windows))]
const fn is_valid_platform_name(_: &[u8]) -> bool {
    true
}

#[cfg(any(windows, test))]
fn is_valid_windows_name(bytes: &[u8]) -> bool {
    if matches!(bytes.last(), Some(b'.' | b' ')) || bytes.iter().any(|&b| matches!(b, b'\\' | b':'))
    {
        return false;
    }

    let stem = bytes.split(|&b| b == b'.').next().unwrap_or_default();
    ![b"CON", b"PRN", b"AUX", b"NUL"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(*device))
        && !matches!(stem, [prefix @ .., b'1'..=b'9']
            if prefix.eq_ignore_ascii_case(b"COM") || prefix.eq_ignore_ascii_case(b"LPT"))
}

/// A handle and its path, resolved from the same append-only cache.
#[derive(Debug)]
pub(super) struct ResolvedPath {
    id: FileHandleU64,
    path: PathBuf,
    depth: usize,
}

impl ResolvedPath {
    pub(super) const fn id(&self) -> FileHandleU64 {
        self.id
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn into_path(self) -> PathBuf {
        self.path
    }

    pub(super) fn join(&self, name: EntryName<'_>) -> PathBuf {
        self.path.join(name)
    }

    /// Returns the parent components below the export root, shallowest first.
    pub(super) fn ancestors_below_root(&self) -> impl Iterator<Item = &Path> {
        ancestors_top_down(&self.path, self.depth)
    }

    pub(super) const fn is_export_root(&self) -> bool {
        self.depth == 0
    }
}

fn ancestors_top_down(path: &Path, depth: usize) -> impl DoubleEndedIterator<Item = &Path> {
    (1..depth)
        .rev()
        .filter_map(|index| path.ancestors().nth(index))
}

#[derive(Clone, Copy)]
pub(super) enum LookupName<'a> {
    CurDir,
    ParentDir,
    Normal(EntryName<'a>),
}

impl<'a> LookupName<'a> {
    pub(super) fn parse(name: &'a OsStr) -> Option<Self> {
        match name.as_encoded_bytes() {
            b"." => Some(Self::CurDir),
            b".." => Some(Self::ParentDir),
            _ => EntryName::new(name).map(Self::Normal),
        }
    }
}

#[must_use]
pub(super) enum HandleLookup<'a> {
    Hit(FileHandleU64),
    Relative {
        dir: ResolvedPath,
        target: FileHandleU64,
    },
    Miss {
        candidate: CandidatePath,
        slot: VacantHandle<'a>,
    },
}

/// The owned path for a cold lookup, separate from its insertion slot.
pub(super) struct CandidatePath {
    path: PathBuf,
    depth: usize,
}

impl CandidatePath {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the candidate's ancestors below the export root, shallowest first.
    pub(super) fn ancestors_below_root(&self) -> impl DoubleEndedIterator<Item = &Path> {
        ancestors_top_down(&self.path, self.depth)
    }
}

/// Registers the candidate only after the caller has validated its path.
#[must_use]
pub(super) struct VacantHandle<'a> {
    cache: &'a SymbolsCache,
    parent_id: FileHandleU64,
    name: EntryName<'a>,
}

impl VacantHandle<'_> {
    pub(super) fn insert(self) -> FileHandleU64 {
        self.cache.insert_child(self.parent_id, self.name)
    }
}

#[derive(Debug)]
struct Node {
    parent: FileHandleU64,
    symbol: Option<Symbol>,
}

#[derive(Debug)]
struct State {
    entries: Vec<Node>,
    children: HashMap<(FileHandleU64, Symbol), FileHandleU64>,
    symbols: SymbolTable,
    symbols_logger: ThresholdLogger,
    children_logger: ThresholdLogger,
}

impl State {
    fn node(&self, id: FileHandleU64) -> Option<&Node> {
        self.entries.get(id_to_index(id)?)
    }

    fn child(&self, parent: FileHandleU64, name: EntryName<'_>) -> Option<FileHandleU64> {
        let symbol = self.symbols.check_interned(name.as_ref())?;
        self.children.get(&(parent, symbol)).copied()
    }

    fn resolve<'a>(&'a self, root: &Path, id: FileHandleU64, mut node: &'a Node) -> ResolvedPath {
        let mut components = Vec::new();
        while let Some(symbol) = node.symbol {
            components.push(symbol);
            node = self.node(node.parent).expect("parent must exist");
        }

        let depth = components.len();
        let mut path = root.to_path_buf();
        for symbol in components.into_iter().rev() {
            path.push(self.symbols.get(symbol).expect("symbol must exist"));
        }
        ResolvedPath { id, path, depth }
    }
}

/// An append-only mapping from validated paths to stable file handles.
/// Hits deliberately skip filesystem checks so an entry keeps its handle across deletion and
/// recreation.
#[derive(Debug)]
pub(super) struct SymbolsCache {
    root: PathBuf,
    state: RwLock<State>,
}

impl SymbolsCache {
    pub(super) const ROOT_ID: FileHandleU64 = FileHandleU64::new(1);

    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            state: RwLock::new(State {
                entries: vec![Node {
                    parent: Self::ROOT_ID,
                    symbol: None,
                }],
                children: HashMap::new(),
                symbols: SymbolTable::new(),
                symbols_logger: ThresholdLogger::new("symbols_table"),
                children_logger: ThresholdLogger::new("children_map"),
            }),
        }
    }

    pub(super) fn resolve(&self, id: FileHandleU64) -> Option<ResolvedPath> {
        let state = self.state.read().expect("lock is poisoned");
        Some(state.resolve(&self.root, id, state.node(id)?))
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        let state = self.state.read().expect("lock is poisoned");
        state.entries.len() == 1 && state.children.is_empty() && state.symbols.is_empty()
    }

    pub(super) fn lookup<'a>(
        &'a self,
        dirid: FileHandleU64,
        name: LookupName<'a>,
    ) -> Option<HandleLookup<'a>> {
        let state = self.state.read().expect("lock is poisoned");
        match name {
            LookupName::Normal(name) => {
                if let Some(id) = state.child(dirid, name) {
                    return Some(HandleLookup::Hit(id));
                }
                let ResolvedPath {
                    mut path, depth, ..
                } = state.resolve(&self.root, dirid, state.node(dirid)?);
                path.push(name);
                Some(HandleLookup::Miss {
                    candidate: CandidatePath {
                        path,
                        depth: depth + 1,
                    },
                    slot: VacantHandle {
                        cache: self,
                        parent_id: dirid,
                        name,
                    },
                })
            }
            LookupName::CurDir | LookupName::ParentDir => {
                let node = state.node(dirid)?;
                let target = if matches!(name, LookupName::CurDir) {
                    dirid
                } else {
                    node.parent
                };
                Some(HandleLookup::Relative {
                    dir: state.resolve(&self.root, dirid, node),
                    target,
                })
            }
        }
    }

    /// Registers an entry under a parent resolved from this cache.
    pub(super) fn get_or_insert(
        &self,
        parent: &ResolvedPath,
        name: EntryName<'_>,
    ) -> FileHandleU64 {
        let state = self.state.read().expect("lock is poisoned");
        if let Some(id) = state.child(parent.id, name) {
            return id;
        }
        drop(state);
        self.insert_child(parent.id, name)
    }

    // Callers have already validated the parent, and entries are never removed.
    fn insert_child(&self, parent: FileHandleU64, name: EntryName<'_>) -> FileHandleU64 {
        let mut state = self.state.write().expect("lock is poisoned");
        debug_assert!(state.node(parent).is_some());
        let name: &OsStr = name.as_ref();
        let symbol = if let Some(symbol) = state.symbols.check_interned(name) {
            if let Some(&id) = state.children.get(&(parent, symbol)) {
                return id;
            }
            symbol
        } else {
            let symbol = state
                .symbols
                .intern(name.to_os_string())
                .expect("symbols table full");
            state.symbols_logger.check_and_log(state.symbols.len());
            symbol
        };

        let id = index_to_id(state.entries.len());
        state.entries.push(Node {
            parent,
            symbol: Some(symbol),
        });
        state.children.insert((parent, symbol), id);
        state.children_logger.check_and_log(state.children.len());
        id
    }
}

fn id_to_index(id: FileHandleU64) -> Option<usize> {
    usize::try_from(id.as_u64().checked_sub(1)?).ok()
}

const fn index_to_id(index: usize) -> FileHandleU64 {
    const _: () = assert!(usize::BITS <= u64::BITS);
    FileHandleU64::new(index as u64 + 1)
}
