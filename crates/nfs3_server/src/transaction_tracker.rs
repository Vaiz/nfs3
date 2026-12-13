use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Detects retransmissions within one connection.
#[derive(Debug)]
pub(crate) struct TransactionTracker {
    state: Mutex<TransactionState>,
}

impl TransactionTracker {
    pub(crate) const fn new(
        retention_period: Duration,
        max_active_transactions: u16,
        trim_limit: usize,
    ) -> Self {
        Self {
            state: Mutex::new(TransactionState {
                transactions: VecDeque::new(),
                retention_period,
                active_transactions: 0,
                max_active_transactions,
                trim_limit,
            }),
        }
    }

    pub(crate) fn start(
        &self,
        xid: u32,
        _now: Instant,
    ) -> Result<TransactionLock<'_>, TransactionError> {
        let mut state = self.state.lock().expect("lock is poisoned");
        let Err(index) = state.find(xid) else {
            return Err(TransactionError::AlreadyExists);
        };
        if state.active_transactions >= state.max_active_transactions {
            return Err(TransactionError::TooManyRequests);
        }

        state.transactions.insert(
            index,
            Transaction {
                xid,
                status: TransactionStatus::InProgress,
            },
        );
        state.active_transactions += 1;
        state.trim_completed();
        Ok(TransactionLock { tracker: self, xid })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TransactionError {
    AlreadyExists,
    TooManyRequests,
}

#[derive(Debug)]
struct TransactionState {
    // XID order supports lookup and approximates age; clients can send XIDs out of order.
    transactions: VecDeque<Transaction>,
    retention_period: Duration,
    active_transactions: u16,
    // Defensive cap: the TCP reply budget limits dispatch before this cap is reached.
    max_active_transactions: u16,
    trim_limit: usize,
}

impl TransactionState {
    fn find(&self, xid: u32) -> Result<usize, usize> {
        self.transactions.binary_search_by_key(&xid, |tx| tx.xid)
    }

    fn trim_completed(&mut self) {
        while self.transactions.len() > self.trim_limit {
            let Some(index) = self
                .transactions
                .iter()
                .position(|tx| matches!(tx.status, TransactionStatus::Completed(_)))
            else {
                break;
            };
            self.transactions.remove(index);
        }
    }

    fn complete(&mut self, xid: u32, now: Instant) {
        let index = self.find(xid).expect("active transaction is tracked");
        self.transactions[index].status = TransactionStatus::Completed(now);
        self.active_transactions -= 1;
        while self
            .transactions
            .front()
            .is_some_and(|tx| tx.is_stale(now, self.retention_period))
        {
            self.transactions.pop_front();
        }
    }
}

#[derive(Debug)]
enum TransactionStatus {
    InProgress,
    Completed(Instant),
}

#[derive(Debug)]
struct Transaction {
    xid: u32,
    status: TransactionStatus,
}

impl Transaction {
    fn is_stale(&self, now: Instant, max_age: Duration) -> bool {
        match self.status {
            TransactionStatus::InProgress => false,
            TransactionStatus::Completed(tx_time) => {
                now.saturating_duration_since(tx_time) > max_age
            }
        }
    }
}

/// Marks an RPC complete when its handler exits.
#[derive(Debug)]
#[must_use]
pub(crate) struct TransactionLock<'a> {
    tracker: &'a TransactionTracker,
    xid: u32,
}

impl Drop for TransactionLock<'_> {
    fn drop(&mut self) {
        let state = self.tracker.state.lock();
        if state.is_err() && std::thread::panicking() {
            return;
        }
        state
            .expect("lock is poisoned")
            .complete(self.xid, Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETENTION: Duration = Duration::from_secs(60);

    #[test]
    fn detects_active_and_completed_duplicates_out_of_order_on_one_connection() {
        let now = Instant::now();
        let tracker = TransactionTracker::new(RETENTION, 4, 8);
        let other_connection = TransactionTracker::new(RETENTION, 4, 8);
        let high = tracker.start(u32::MAX, now).expect("start high XID");
        let low = tracker.start(0, now).expect("start wrapped XID");
        let _middle = tracker.start(12, now).expect("start intermediate XID");
        assert_eq!(
            tracker.start(u32::MAX, now).expect_err("active duplicate"),
            TransactionError::AlreadyExists
        );
        drop(low);
        assert_eq!(
            tracker.start(0, now).expect_err("completed duplicate"),
            TransactionError::AlreadyExists
        );
        let _independent = other_connection
            .start(0, now)
            .expect("different connection");
        drop(high);
    }

    #[test]
    fn rejects_at_active_limit_without_claiming_the_xid() {
        let now = Instant::now();
        let tracker = TransactionTracker::new(RETENTION, 1, 4);
        let first = tracker.start(1, now).expect("start first call");
        assert_eq!(
            tracker
                .start(1, now)
                .expect_err("duplicate takes precedence"),
            TransactionError::AlreadyExists
        );
        assert_eq!(
            tracker.start(2, now).expect_err("active limit"),
            TransactionError::TooManyRequests
        );
        drop(first);
        let _second = tracker.start(2, now).expect("completion frees a slot");
    }

    #[test]
    fn trims_completed_entries_even_with_an_active_xid_at_the_front() {
        let now = Instant::now();
        let tracker = TransactionTracker::new(RETENTION, 2, 3);
        let _first = tracker.start(1, now).expect("keep the lowest XID active");
        drop(tracker.start(2, now).expect("start second call"));
        drop(tracker.start(3, now).expect("start third call"));
        drop(tracker.start(4, now).expect("start fourth call"));

        for xid in [1, 3, 4] {
            assert_eq!(
                tracker.start(xid, now).expect_err("retained XID"),
                TransactionError::AlreadyExists
            );
        }
        let _reused = tracker.start(2, now).expect("oldest completed XID trimmed");
    }

    #[test]
    fn dropping_a_call_prunes_only_the_stale_completed_prefix() {
        let now = Instant::now();
        let retention = Duration::from_millis(1);
        let tracker = TransactionTracker::new(retention, 3, 8);
        drop(tracker.start(1, now).expect("start first call"));
        let active = tracker.start(2, now).expect("start second call");
        drop(tracker.start(3, now).expect("start third call"));
        let last = tracker.start(4, now).expect("start fourth call");

        let completed_at = now.checked_sub(retention * 2).expect("earlier instant");
        let mut state = tracker.state.lock().expect("lock is poisoned");
        state.transactions[0].status = TransactionStatus::Completed(completed_at);
        state.transactions[2].status = TransactionStatus::Completed(completed_at);
        drop(state);
        drop(last);
        assert_eq!(
            tracker
                .start(3, now)
                .expect_err("active prefix stops pruning"),
            TransactionError::AlreadyExists
        );
        let _reused = tracker.start(1, now).expect("stale prefix was pruned");
        drop(active);
    }

    #[test]
    fn completion_age_saturates_and_retention_boundary_is_inclusive() {
        let now = Instant::now();
        let tx = Transaction {
            xid: 1,
            status: TransactionStatus::Completed(now + RETENTION),
        };
        assert!(!tx.is_stale(now, RETENTION));
        assert!(!tx.is_stale(now + RETENTION * 2, RETENTION));
        assert!(tx.is_stale(now + RETENTION * 3, RETENTION));
    }
}
