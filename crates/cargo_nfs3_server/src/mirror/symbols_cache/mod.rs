#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use intaglio::Symbol;
use intaglio::osstr::SymbolTable;
use nfs3_server::vfs::FileHandleU64;

use crate::threshold_logger::ThresholdLogger;

/// A single entry name, safe to append to a directory path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EntryName<'a>(&'a OsStr);

impl<'a> EntryName<'a> {
    pub(super) fn new(name: &'a OsStr) -> Option<Self> {
        let bytes = name.as_encoded_bytes();
        if matches!(bytes, b"" | b"." | b"..") || bytes.iter().any(|&b| matches!(b, b'/' | 0)) {
            return None;
        }
        #[cfg(windows)]
        if bytes.iter().any(|&b| matches!(b, b'\\' | b':')) {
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
        dir_path: PathBuf,
        target: FileHandleU64,
    },
    Miss(VacantHandle<'a>),
}

/// A cold lookup's candidate. No lock is held while the caller verifies the path.
#[must_use]
pub(super) struct VacantHandle<'a> {
    cache: &'a SymbolsCache,
    parent_id: FileHandleU64,
    path: PathBuf,
    name: EntryName<'a>,
}

impl VacantHandle<'_> {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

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
    path_to_id_logger: ThresholdLogger,
}

impl State {
    fn node(&self, id: FileHandleU64) -> Option<&Node> {
        self.entries.get(id_to_index(id)?)
    }

    fn child(&self, parent: FileHandleU64, name: EntryName<'_>) -> Option<FileHandleU64> {
        let symbol = self.symbols.check_interned(name.as_ref())?;
        self.children.get(&(parent, symbol)).copied()
    }

    fn path<'a>(&'a self, root: &Path, mut node: &'a Node) -> PathBuf {
        let mut components = Vec::new();
        while let Some(symbol) = node.symbol {
            components.push(symbol);
            node = self.node(node.parent).expect("parent must exist");
        }

        let mut path = root.to_path_buf();
        for symbol in components.into_iter().rev() {
            path.push(self.symbols.get(symbol).expect("symbol must exist"));
        }
        path
    }
}

/// An append-only mapping from validated paths to stable file handles.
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
                path_to_id_logger: ThresholdLogger::new("path_to_id_map"),
            }),
        }
    }

    pub(super) fn path(&self, id: FileHandleU64) -> Option<PathBuf> {
        let state = self.state.read().expect("lock is poisoned");
        Some(state.path(&self.root, state.node(id)?))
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
                let mut path = state.path(&self.root, state.node(dirid)?);
                path.push(name);
                Some(HandleLookup::Miss(VacantHandle {
                    cache: self,
                    parent_id: dirid,
                    path,
                    name,
                }))
            }
            LookupName::CurDir | LookupName::ParentDir => {
                let node = state.node(dirid)?;
                let target = if matches!(name, LookupName::CurDir) {
                    dirid
                } else {
                    node.parent
                };
                Some(HandleLookup::Relative {
                    dir_path: state.path(&self.root, node),
                    target,
                })
            }
        }
    }

    pub(super) fn get_or_insert(
        &self,
        parent_id: FileHandleU64,
        name: EntryName<'_>,
    ) -> Option<FileHandleU64> {
        let state = self.state.read().expect("lock is poisoned");
        if let Some(id) = state.child(parent_id, name) {
            return Some(id);
        }
        state.node(parent_id)?;
        drop(state);
        Some(self.insert_child(parent_id, name))
    }

    // Callers have already validated the parent, and entries are never removed.
    fn insert_child(&self, parent: FileHandleU64, name: EntryName<'_>) -> FileHandleU64 {
        let mut state = self.state.write().expect("lock is poisoned");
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

        let id = FileHandleU64::new(
            u64::try_from(state.entries.len()).expect("entry count fits in u64") + 1,
        );
        state.entries.push(Node {
            parent,
            symbol: Some(symbol),
        });
        state.children.insert((parent, symbol), id);
        state.path_to_id_logger.check_and_log(state.children.len());
        id
    }
}

fn id_to_index(id: FileHandleU64) -> Option<usize> {
    usize::try_from(id.as_u64().checked_sub(1)?).ok()
}
