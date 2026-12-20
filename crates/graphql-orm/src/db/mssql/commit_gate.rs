use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

/// Local evidence about one SQL Server commit submission. Never infer
/// rollback from cancellation, a timeout or a missing acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[non_exhaustive]
pub enum MssqlCommitStatus {
    /// The transaction has not yet passed the gate. It may still do so.
    Pending,
    /// The ORM will never submit this commit. This does not confirm that
    /// the server has finished rolling back or releasing locks.
    Prevented,
    /// The gate admitted backend commit. Physical submission is possible.
    InFlight,
    /// The driver acknowledged the commit and session reset batch.
    Acknowledged,
    /// Commit was admitted but the driver failed or was dropped before
    /// acknowledgement. Reconcile before attempting another mutation.
    Unknown,
}

/// Read-only, process-local progress of a single gated SQL Server transaction.
///
/// Clone this before cancellation is possible. Dropping a watch does not
/// cancel anything. The watch holds neither the gate nor its permit.
#[derive(Clone, Debug)]
pub struct MssqlCommitWatch(Arc<AtomicU8>);

impl MssqlCommitWatch {
    /// Return the current evidence. Pending and in-flight are nonterminal.
    pub fn status(&self) -> MssqlCommitStatus {
        use MssqlCommitStatus::*;
        match self.0.load(Ordering::Acquire) {
            v if v == Pending as u8 => Pending,
            v if v == Prevented as u8 => Prevented,
            v if v == InFlight as u8 => InFlight,
            v if v == Acknowledged as u8 => Acknowledged,
            _ => Unknown,
        }
    }

    fn publish(&self, status: MssqlCommitStatus) {
        self.0.store(status as u8, Ordering::Release);
    }
}

type Permit = Box<dyn Send>;
type Decide = Box<dyn FnOnce() -> Option<Permit> + Send + Sync>;

pub(crate) struct CommitGate {
    decide: Decide,
    progress: Progress,
}

// One writer moves from the transaction to the commit driver. Unwinding,
// dropping an inline commit and shutdown of a detached task all end here.
struct Progress(MssqlCommitWatch);

impl Drop for Progress {
    fn drop(&mut self) {
        use MssqlCommitStatus::*;
        match self.0.status() {
            Pending => self.0.publish(Prevented),
            InFlight => self.0.publish(Unknown),
            _ => {}
        }
    }
}

impl CommitGate {
    pub(crate) fn new<P: Send + 'static>(
        decide: impl FnOnce() -> Option<P> + Send + Sync + 'static,
    ) -> (Self, MssqlCommitWatch) {
        let watch = MssqlCommitWatch(Arc::new(AtomicU8::new(MssqlCommitStatus::Pending as u8)));
        (
            Self {
                decide: Box::new(move || decide().map(|p| Box::new(p) as Permit)),
                progress: Progress(watch.clone()),
            },
            watch,
        )
    }

    pub(crate) fn enter(self) -> Option<CommitPermit> {
        let permit = (self.decide)()?;
        self.progress.0.publish(MssqlCommitStatus::InFlight);
        Some(CommitPermit {
            progress: self.progress,
            _permit: permit,
        })
    }
}

pub(crate) struct CommitPermit {
    // Publish the terminal observation before releasing the host permit.
    progress: Progress,
    _permit: Permit,
}

impl CommitPermit {
    pub(crate) fn wrap<'a>(
        permit: Option<Self>,
        commit: futures::future::BoxFuture<'a, crate::Result<()>>,
    ) -> futures::future::BoxFuture<'a, crate::Result<()>> {
        let Some(permit) = permit else { return commit };
        Box::pin(async move {
            // The inner future is dropped before the permit on cancellation.
            let guard = permit;
            let result = commit.await;
            if result.is_ok() {
                guard.progress.0.publish(MssqlCommitStatus::Acknowledged);
            }
            drop(guard);
            result
        })
    }
}
