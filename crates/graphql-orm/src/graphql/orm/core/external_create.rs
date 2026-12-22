use std::sync::{Arc, Mutex};

use super::super::MssqlBackend;
use super::MutationContext;
use super::mutation_context::WriteTransaction;

/// Result of an authorized, serialized external journal lookup.
pub enum ExternalCreateDecision<R, C> {
    /// The host found an exact finalized receipt. Disclosure is still checked.
    Replay(R),
    /// The host durably claimed a new operation before returning this state.
    Claimed(C),
}

/// Terminal local evidence for a fresh external journal claim.
///
/// This is process-local evidence only. Never repeat a mutation based on
/// cancellation, absence of a report or elapsed time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ExternalCreateOutcome {
    /// The ORM submitted no COMMIT. Statements may have run and locks may
    /// remain. This does not confirm a rollback.
    NotSubmitted,
    /// SQL Server confirmed that it rolled back the transaction this create
    /// began, and that no transaction remained open.
    RolledBack,
    /// The create may be committed. Either COMMIT was submitted without an
    /// acknowledgement, or the server did not confirm that the transaction
    /// that ended is the one this create began. A trigger, or other SQL that
    /// the create ran, may have ended that one first. Reconcile before
    /// releasing the claim.
    Indeterminate,
    /// SQL Server acknowledged the commit of the transaction this create
    /// began. Journal finalization was not confirmed.
    /// The local write may itself have succeeded. Reconcile both stores.
    Acknowledged,
    /// SQL Server acknowledged commit and the host confirmed finalization.
    Finalized,
}

type InstallGate =
    Box<dyn FnOnce(&mut MutationContext<'_, MssqlBackend>) -> async_graphql::Result<()> + Send>;

/// One fresh create's synchronous SQL Server decision and watch handoff.
///
/// The generated transaction owner installs the gate. Neither callback
/// receives the transaction or can replace an existing gate.
#[must_use]
pub struct ExternalCreateCommitGate(InstallGate);

impl ExternalCreateCommitGate {
    /// Supply the decision for [`MutationContext::set_mssql_commit_gate`] and
    /// a fallible handoff of its watch to an independent host supervisor.
    /// Both callbacks must be bounded, nonblocking and free of I/O.
    ///
    /// Return an error from `transfer` if the supervisor cannot retain the watch.
    /// This refuses the create before input transforms or mutation hooks run.
    /// After all transactional work and [`ExternalCreateReceipt::before_commit`],
    /// `decide` returns `None` to prevent submission or `Some(permit)` to admit it.
    /// The permit follows the driver through completion or disposal. Its
    /// destructor must be nonblocking. A watch never proves journal finalization.
    pub fn new<P: Send + 'static>(
        decide: impl FnOnce() -> Option<P> + Send + Sync + 'static,
        transfer: impl FnOnce(crate::db::mssql::MssqlCommitWatch) -> async_graphql::Result<()>
        + Send
        + 'static,
    ) -> Self {
        Self(Box::new(move |tx| {
            let watch = tx
                .set_mssql_commit_gate(decide)
                .map_err(crate::graphql::errors::OrmPublicError::into_graphql_error)?;
            transfer(watch)
        }))
    }
}

/// A host journal outside SQL Server for a standalone generated create
/// with `external_create_receipt = "Receipt"`. Use an owned GraphQL output
/// containing only immutable, independently disclosable fields.
///
/// The host owns durable serialization, exact matching, reconciliation and
/// retention. Never release a durable claim just because a guard drops.
/// No distributed transaction, automatic retry or recovery is provided.
pub trait ExternalCreateReceipt<Row, Input, Transient = ()>:
    async_graphql::OutputType + Sized + Send + Sync + 'static
{
    /// Invocation-local state, available via [MutationContext::external_create_claim].
    /// Collect receipt data in the transactional hooks. Keep journal I/O out
    /// of the target transaction.
    type Claim: Send + Sync + 'static;

    /// After request, entity and original field checks, before target checkout,
    /// authorize the operation and its transient input, then serialize by key.
    /// Bind principal, tenant, operation and all original arguments. Refuse
    /// conflicts, unresolved or expired claims and denials with an error.
    /// With no transient argument the type defaults to () and the value is None.
    fn admit(
        ctx: &async_graphql::Context<'_>,
        input: &Input,
        transient: Option<&Transient>,
    ) -> impl std::future::Future<
        Output = async_graphql::Result<ExternalCreateDecision<Self, Self::Claim>>,
    > + Send;

    /// Optionally supply an invocation-specific gate after checkout, before
    /// staging a fresh create. The default keeps ungated behavior. Never called
    /// on replay. Setup must be synchronous, bounded and free of I/O.
    ///
    /// # Errors
    ///
    /// Return an error if a required gate cannot be prepared. Setup, registration
    /// and watch handoff failures request rollback and refuse the create.
    fn commit_gate(
        _claim: &Self::Claim,
    ) -> async_graphql::Result<Option<ExternalCreateCommitGate>> {
        Ok(None)
    }

    /// Check a fresh claim after transactional work, before commit admission.
    /// The target transaction still holds locks. Bound any wait and keep
    /// journal writes in [`Self::finalize`]. For a condition that must hold
    /// at submission, recheck it synchronously in [`Self::commit_gate`]'s
    /// decision callback. The default succeeds immediately.
    ///
    /// # Errors
    ///
    /// An error refuses submission and requests rollback. Cancellation
    /// while pending does not establish that rollback has finished.
    fn before_commit(
        _claim: &Self::Claim,
    ) -> impl std::future::Future<Output = async_graphql::Result<()>> + Send {
        std::future::ready(Ok(()))
    }

    /// Persist the immutable receipt and return it only on confirmed local
    /// success. Runs as the first deferred action after target commit and
    /// connection release. May run detached after caller cancellation.
    fn finalize(
        claim: &Self::Claim,
    ) -> impl std::future::Future<Output = async_graphql::Result<Self>> + Send;

    /// Check current disclosure of every field on both fresh and replay paths.
    /// All journal errors become the same fixed refusal.
    fn authorize_read(
        &self,
        ctx: &async_graphql::Context<'_>,
        input: &Input,
    ) -> impl std::future::Future<Output = async_graphql::Result<()>> + Send;

    /// Observe terminal evidence once on drop, possibly on another task or
    /// during unwinding. Must be nonblocking, panic-free and perform no I/O.
    /// Process loss may prevent this callback entirely.
    fn completed(claim: &Self::Claim, outcome: ExternalCreateOutcome);
}

// The transaction, typed hook slot and first deferred action share one
// invocation. Only the driver and finalizer advance its evidence.
pub(crate) struct ExternalClaim<C> {
    value: C,
    outcome: Mutex<ExternalCreateOutcome>,
    completed: fn(&C, ExternalCreateOutcome),
}

impl<C> Drop for ExternalClaim<C> {
    fn drop(&mut self) {
        let outcome = *self
            .outcome
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (self.completed)(&self.value, outcome);
    }
}

pub(crate) trait ExternalProgress: Send + Sync {
    fn publish(&self, outcome: ExternalCreateOutcome);
}

impl<C: Send + Sync> ExternalProgress for ExternalClaim<C> {
    fn publish(&self, outcome: ExternalCreateOutcome) {
        *self
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = outcome;
    }
}

impl<C: Send + Sync + 'static> ExternalClaim<C> {
    pub(crate) fn new(value: C, completed: fn(&C, ExternalCreateOutcome)) -> Arc<Self> {
        Arc::new(Self {
            value,
            completed,
            outcome: Mutex::new(ExternalCreateOutcome::NotSubmitted),
        })
    }

    pub(crate) fn value(&self) -> &C {
        &self.value
    }

    /// Keep evidence that never confirmed the commit as it is.
    fn finalized(&self) {
        let mut outcome = self
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *outcome == ExternalCreateOutcome::Acknowledged {
            *outcome = ExternalCreateOutcome::Finalized;
        }
    }

    pub(crate) async fn attach<R, Input, Transient, Row>(
        self: Arc<Self>,
        tx: &mut MutationContext<'_, MssqlBackend>,
    ) -> async_graphql::Result<tokio::sync::oneshot::Receiver<R>>
    where
        R: ExternalCreateReceipt<Row, Input, Transient, Claim = C>,
    {
        let WriteTransaction::Owned(driver) = &mut tx.tx else {
            return Err(crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error());
        };
        // No host SQL has run, so this is the transaction the create began.
        driver.identify().await.map_err(|_| {
            crate::graphql::errors::OrmPublicError::forbidden().into_graphql_error()
        })?;
        driver.external_create = Some(self.clone());
        if let Some(ExternalCreateCommitGate(install)) = R::commit_gate(&self.value)? {
            install(tx)?;
        }
        tx.insert_extension(self.clone())
            .map_err(crate::graphql::errors::OrmPublicError::into_graphql_error)?;
        tx.__hold_events_until_commit();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tx.defer(move |_| async move {
            // Never forward journal diagnostics to post-commit logging.
            if let Ok(receipt) = R::finalize(&self.value).await {
                self.finalized();
                let _ = sender.send(receipt);
            }
            Ok::<_, String>(())
        });
        Ok(receiver)
    }
}

impl MutationContext<'_, MssqlBackend> {
    /// Borrow the claim in the original create's Before or After hook.
    /// Nested hooks cannot read or modify the outer operation's receipt state,
    /// even when they use the same claim type.
    pub fn external_create_claim<C: Send + Sync + 'static>(&self) -> Option<&C> {
        if self.hook_depth.load(std::sync::atomic::Ordering::Relaxed) != 1 {
            return None;
        }
        self.extension::<Arc<ExternalClaim<C>>>()
            .map(|state| &state.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finalization_never_upgrades_evidence_that_is_not_a_confirmed_commit() {
        use ExternalCreateOutcome::*;
        for (reached, reported) in [
            (Acknowledged, Finalized),
            (Indeterminate, Indeterminate),
            (NotSubmitted, NotSubmitted),
        ] {
            let seen = Arc::new(Mutex::new(None));
            let claim = ExternalClaim::new(seen.clone(), |seen, outcome| {
                *seen.lock().unwrap() = Some(outcome);
            });
            claim.publish(reached);
            claim.finalized();
            drop(claim);
            assert_eq!(*seen.lock().unwrap(), Some(reported));
        }
    }
}
