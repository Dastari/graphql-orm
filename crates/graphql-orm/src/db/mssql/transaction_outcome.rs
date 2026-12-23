use std::sync::{Arc, Mutex, PoisonError};

/// How one [`Database::transaction_with_outcome`] call ended on SQL Server.
///
/// The driver records it at the statement boundaries of that exact call. It
/// never comes from the returned error, a log or an observer. Only
/// [`RolledBack`](Self::RolledBack) confirms a rollback. Treat every value
/// you do not handle, and a call that never returned, like
/// [`Unknown`](Self::Unknown).
///
/// [`Database::transaction_with_outcome`]: crate::db::Database::transaction_with_outcome
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MssqlTransactionOutcome {
    /// The callback never ran. The call was refused before it reached the
    /// server, no connection was available, or the server answered the begin
    /// batch with an error.
    NotStarted,
    /// The ORM never submitted `COMMIT`. The session was still in the
    /// transaction this call began, rolled it back when the ORM asked,
    /// answered in full, and reported that no transaction remained open.
    /// Writes made outside that transaction are not covered.
    RolledBack,
    /// The session was still in the transaction this call began, and the
    /// server acknowledged its commit and the session reset after it.
    Committed,
    /// Nothing above was proven. The work may be committed, rolled back or
    /// still being rolled back. Reconcile before repeating it.
    Unknown,
}

/// One call's outcome, shared between the runner and its driver transaction.
#[derive(Clone)]
pub(crate) struct OutcomeSlot(Arc<Mutex<MssqlTransactionOutcome>>);

impl OutcomeSlot {
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(MssqlTransactionOutcome::NotStarted)))
    }

    pub(crate) fn publish(&self, outcome: MssqlTransactionOutcome) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = outcome;
    }

    pub(crate) fn get(&self) -> MssqlTransactionOutcome {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
