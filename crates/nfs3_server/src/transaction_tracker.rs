use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEFAULT_RETENTION_PERIOD: Duration = Duration::from_secs(60);
const DEFAULT_TRIM_LIMIT: usize = 2048;

/// Detects retransmissions within a single TCP connection.
///
/// The server does not cache replies as described in RFC 1813. Suppressing a
/// retransmission after a reconnect could leave the client waiting for a reply
/// it can no longer receive, so deduplication state is discarded when the
/// connection closes.
pub(crate) struct TransactionTracker {
    state: Mutex<TransactionState>,
    retention_period: Duration,
    trim_limit: usize,
}

impl TransactionTracker {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(TransactionState::default()),
            retention_period: DEFAULT_RETENTION_PERIOD,
            trim_limit: DEFAULT_TRIM_LIMIT,
        }
    }

    #[cfg(test)]
    fn with_config(retention_period: Duration, trim_limit: usize) -> Self {
        Self {
            retention_period,
            trim_limit,
            ..Self::new()
        }
    }

    pub(crate) fn start(&self, xid: u32) -> Option<TransactionGuard<'_>> {
        let mut state = self.state.lock().expect("lock is poisoned");
        match state.entries.entry(xid) {
            Entry::Vacant(entry) => {
                entry.insert(TransactionStatus::InProgress);
            }
            Entry::Occupied(entry) => {
                if matches!(entry.get(), TransactionStatus::InProgress) {
                    return None;
                }
                self.prune_expired(&mut state, Instant::now());
                let Entry::Vacant(entry) = state.entries.entry(xid) else {
                    return None;
                };
                entry.insert(TransactionStatus::InProgress);
            }
        }
        Some(TransactionGuard { tracker: self, xid })
    }

    fn prune_expired(&self, state: &mut TransactionState, now: Instant) {
        while state.completed_order.front().is_some_and(|&xid| {
            now.saturating_duration_since(state.completed_at(xid)) > self.retention_period
        }) {
            state.evict_oldest_completion();
        }
    }
}

#[derive(Default)]
struct TransactionState {
    entries: HashMap<u32, TransactionStatus>,
    completed_order: VecDeque<u32>,
}

impl TransactionState {
    fn completed_at(&self, xid: u32) -> Instant {
        match self.entries.get(&xid) {
            Some(TransactionStatus::Completed(at)) => *at,
            _ => panic!("completion queue must reference a completed transaction"),
        }
    }

    fn complete(&mut self, xid: u32, mut now: Instant) {
        if let Some(&last_xid) = self.completed_order.back() {
            // Mutex acquisition can reorder timestamps sampled by different threads.
            now = now.max(self.completed_at(last_xid));
        }
        *self
            .entries
            .get_mut(&xid)
            .expect("active transaction is tracked") = TransactionStatus::Completed(now);
        self.completed_order.push_back(xid);
    }

    fn evict_oldest_completion(&mut self) -> bool {
        let Some(xid) = self.completed_order.pop_front() else {
            return false;
        };
        self.entries
            .remove(&xid)
            .expect("completed transaction is tracked");
        true
    }
}

enum TransactionStatus {
    InProgress,
    Completed(Instant),
}

/// Marks an RPC complete when its handler finishes, is cancelled, or panics.
#[must_use]
pub(crate) struct TransactionGuard<'a> {
    tracker: &'a TransactionTracker,
    xid: u32,
}

impl Drop for TransactionGuard<'_> {
    fn drop(&mut self) {
        let mut state = match self.tracker.state.lock() {
            Ok(state) => state,
            Err(_) if std::thread::panicking() => return,
            Err(error) => panic!("lock is poisoned: {error}"),
        };
        let now = Instant::now();
        state.complete(self.xid, now);
        self.tracker.prune_expired(&mut state, now);
        while state.entries.len() > self.tracker.trim_limit {
            if !state.evict_oldest_completion() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_active_and_completed_duplicates_only_on_the_same_connection() {
        let tracker = TransactionTracker::new();
        let active = tracker.start(42).expect("start call");
        assert!(tracker.start(42).is_none());
        drop(active);
        assert!(tracker.start(42).is_none());

        let other_connection = TransactionTracker::new();
        let _independent = other_connection.start(42).expect("different connection");
    }

    #[test]
    fn trims_pre_wrap_completions_before_newly_wrapped_xids() {
        let tracker = TransactionTracker::with_config(DEFAULT_RETENTION_PERIOD, 4);
        let _active = tracker.start(u32::MAX - 2).expect("keep the call active");
        for xid in [u32::MAX - 1, u32::MAX, 0, 1, 2] {
            drop(tracker.start(xid).expect("start new call"));
        }

        for xid in [u32::MAX - 2, 0, 1, 2] {
            assert!(tracker.start(xid).is_none(), "XID {xid} should be retained");
        }
        let _first = tracker
            .start(u32::MAX - 1)
            .expect("oldest completion trimmed");
        let _second = tracker
            .start(u32::MAX)
            .expect("next oldest completion trimmed");
    }

    #[test]
    fn accepts_expired_duplicate_without_an_intervening_completion() {
        let retention = Duration::from_millis(1);
        let tracker = TransactionTracker::with_config(retention, 8);
        let xid = 42;
        drop(tracker.start(xid).expect("start call"));
        let completed_at = Instant::now()
            .checked_sub(retention * 2)
            .expect("earlier instant");
        tracker
            .state
            .lock()
            .expect("lock is poisoned")
            .entries
            .insert(xid, TransactionStatus::Completed(completed_at));

        let _retransmission = tracker.start(xid).expect("expired XID can be reused");
    }

    #[test]
    fn prunes_expired_prefix_in_completion_order() {
        let retention = Duration::from_secs(1);
        let tracker = TransactionTracker::with_config(retention, 8);
        let mut state = tracker.state.lock().expect("lock is poisoned");
        let earlier = Instant::now();
        let later = earlier + retention * 2;
        for (xid, at) in [(7, earlier), (2, later), (1, earlier)] {
            state.entries.insert(xid, TransactionStatus::InProgress);
            state.complete(xid, at);
        }

        tracker.prune_expired(&mut state, later);
        assert!(!state.entries.contains_key(&7));
        assert_eq!(state.completed_order, [2, 1]);
        assert_eq!(state.completed_at(1), later);
        tracker.prune_expired(&mut state, later + retention);
        assert_eq!(state.completed_order, [2, 1]);
        tracker.prune_expired(&mut state, later + retention * 2);
        assert!(state.entries.is_empty());
        assert!(state.completed_order.is_empty());
    }

    #[test]
    fn completes_and_trims_xid_when_handler_panics() {
        let tracker = TransactionTracker::with_config(DEFAULT_RETENTION_PERIOD, 2);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = tracker.start(10).expect("start panicked call");
            panic!("simulated handler panic");
        }));
        assert!(result.is_err());

        // Still deduplicated immediately after panic, but recorded as completed so it trims.
        assert!(tracker.start(10).is_none());
        drop(tracker.start(11).expect("start second call"));
        drop(tracker.start(12).expect("start third call"));

        let _reused = tracker
            .start(10)
            .expect("panicked XID should be trimmed as a completed entry");
    }

    #[test]
    fn skips_cleanup_during_unwind_when_lock_is_poisoned() {
        let tracker = TransactionTracker::new();
        let guard = tracker.start(1).expect("start call");

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _locked = tracker.state.lock().expect("acquire state lock");
            panic!("poison tracker lock");
        }));
        assert!(tracker.state.is_poisoned());

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = guard;
            panic!("unwind with poisoned tracker");
        }));
        assert!(result.is_err());
    }
}
