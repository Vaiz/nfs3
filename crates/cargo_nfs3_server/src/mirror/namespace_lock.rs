use std::sync::Arc;

use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};

/// Coordinates mirror namespace changes with operations that use paths or descriptors.
/// It does not serialize changes made by other processes.
///
/// Tokio's `RwLock` is write-preferring. Never acquire a guard from this lock
/// while already holding one in the same task. Acquire it before either the
/// file cache state mutex or the symbols cache lock; those locks are not nested.
/// Path operations share this gate with cached I/O, including durable writes
/// and commits that may hold a read guard through an fsync.
#[derive(Debug, Clone, Default)]
pub(super) struct NamespaceLock(Arc<RwLock<u64>>);

impl NamespaceLock {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) async fn read(&self) -> NamespaceReadGuard {
        let guard = Arc::clone(&self.0).read_owned().await;
        NamespaceReadGuard {
            generation: *guard,
            _guard: guard,
        }
    }

    pub(super) async fn write(&self) -> NamespaceWriteGuard {
        let mut guard = Arc::clone(&self.0).write_owned().await;
        *guard = guard.wrapping_add(1);
        NamespaceWriteGuard(guard)
    }
}

pub(super) trait NamespaceGuard: Sync {}

/// Evidence that the caller is running inside a file-cache mutation.
#[derive(Debug)]
pub(super) struct NamespaceWriteProof(());

impl NamespaceGuard for NamespaceWriteProof {}

#[must_use]
#[derive(Debug)]
pub(super) struct NamespaceReadGuard {
    _guard: OwnedRwLockReadGuard<u64>,
    generation: u64,
}

impl NamespaceReadGuard {
    pub(super) const fn generation(&self) -> u64 {
        self.generation
    }
}

impl NamespaceGuard for NamespaceReadGuard {}

#[must_use]
#[derive(Debug)]
#[expect(dead_code, reason = "The owned guard is held for its drop effect")]
pub(super) struct NamespaceWriteGuard(OwnedRwLockWriteGuard<u64>);

impl NamespaceWriteGuard {
    #[expect(
        clippy::unused_self,
        reason = "Only a held write guard can issue the proof"
    )]
    pub(super) const fn proof(&self) -> NamespaceWriteProof {
        NamespaceWriteProof(())
    }
}
