use std::time::Instant;

use nfs3_server::vfs::FileHandleU64;

use super::{CachedFile, FileCache, OpenFile};

/// A reusable open file or an opportunity to cache a newly opened one.
#[derive(Debug)]
pub(in crate::mirror) enum Lookup<'a> {
    Hit(OccupiedEntry<'a>),
    Miss(VacantEntry<'a>),
}

/// A cache hit bound to the exact descriptor that was looked up.
#[derive(Debug)]
pub(in crate::mirror) struct OccupiedEntry<'a> {
    pub(super) cache: &'a FileCache,
    pub(super) handle: FileHandleU64,
    pub(super) file: OpenFile,
}

impl<'a> OccupiedEntry<'a> {
    /// Borrows the descriptor associated with this hit.
    pub(in crate::mirror) const fn file(&self) -> &OpenFile {
        &self.file
    }

    /// Evicts this descriptor if still cached and returns a slot for reopening it.
    pub(in crate::mirror) fn evict_for_reopen(self) -> VacantEntry<'a> {
        VacantEntry {
            cache: self.cache,
            handle: self.handle,
            generation: self.remove_if_current(),
        }
    }

    /// Evicts this descriptor if it has not already been replaced.
    pub(in crate::mirror) fn remove(self) {
        self.remove_if_current();
    }

    fn remove_if_current(&self) -> u64 {
        let (removed, generation) = {
            let mut state = self.cache.state.lock().expect("lock is poisoned");
            let removed = if state
                .entries
                .get(&self.handle)
                .is_some_and(|entry| entry.file.ptr_eq(&self.file))
            {
                state.generation = state.generation.wrapping_add(1);
                state.entries.remove(&self.handle)
            } else {
                None
            };
            (removed, state.generation)
        };
        drop(removed);
        generation
    }
}

/// Single-use insertion slot for a handle at the generation observed on a miss.
#[derive(Debug)]
#[must_use]
pub(in crate::mirror) struct VacantEntry<'a> {
    pub(super) cache: &'a FileCache,
    pub(super) handle: FileHandleU64,
    pub(super) generation: u64,
}

impl<'a> VacantEntry<'a> {
    /// Caches an eligible file and returns a hit bound to it, unless invalidation
    /// changed the generation or the insertion would replace a writable file
    /// with a read-only one.
    pub(in crate::mirror) fn insert(self, file: &OpenFile) -> Option<OccupiedEntry<'a>> {
        if !file.is_cacheable() {
            return None;
        }
        let capacity = self.cache.max_capacity.get();
        let idle_timeout = self.cache.idle_timeout;
        let mut expired = Vec::new();
        let (evicted, replaced) = {
            let mut state = self.cache.state.lock().expect("lock is poisoned");
            if state.generation != self.generation
                || !file.is_writable()
                    && state
                        .entries
                        .get(&self.handle)
                        .is_some_and(|entry| entry.file.is_writable())
            {
                return None;
            }

            let now = Instant::now();
            let mut evicted = None;
            if !state.entries.contains_key(&self.handle) && state.entries.len() >= capacity {
                expired = state.take_expired(now, idle_timeout);
                if state.entries.len() >= capacity
                    && let Some(least_recent) = state
                        .entries
                        .iter()
                        .min_by_key(|(_, entry)| entry.last_used)
                        .map(|(handle, _)| *handle)
                {
                    evicted = state.entries.remove(&least_recent);
                }
            }
            let replaced = state.entries.insert(
                self.handle,
                CachedFile {
                    file: file.clone(),
                    last_used: now,
                },
            );
            (evicted, replaced)
        };
        drop((expired, evicted, replaced));
        Some(OccupiedEntry {
            cache: self.cache,
            handle: self.handle,
            file: file.clone(),
        })
    }
}
