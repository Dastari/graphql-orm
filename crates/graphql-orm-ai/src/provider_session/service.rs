use async_trait::async_trait;
use time::Duration;

use crate::{AiError, AiRunLease};

use super::{
    AiOpenedProviderSession, AiProviderSessionAbsenceProof, AiProviderSessionBindRequest,
    AiProviderSessionBindingView, AiProviderSessionClaim, AiProviderSessionCleanupClaim,
    AiProviderSessionCommit, AiProviderSessionDeletionRequest, AiProviderSessionDescriptor,
    AiProviderSessionParkedWait, AiProviderSessionRebindAuthorization,
    AiProviderSessionRunDisposition, AiProviderSessionState, AiProviderSessionTurnPlan,
    AiProviderSessionWaitParkRequest, AiProviderStaticOfferingResetRequest,
};

/// Durable provider-session lifecycle owned by the AI persistence boundary.
///
/// None of these operations grants provider egress or application-tool
/// authority. Provider transport still requires current rules, egress,
/// budgets, and coordinator fencing.
#[async_trait]
pub trait AiProviderSessionService: Send + Sync {
    /// Fences the exact old cursor into cleanup for one verified native continuation offering.
    ///
    /// Current access, same running lease/descriptor, independently verified completed
    /// checkpoint, consumed approval and settled preceding budgets remain mandatory. The
    /// returned request is only for the registered deletion adapter. No new cursor or business
    /// input may be admitted before exact absence is committed.
    ///
    /// # Errors
    /// Defaults closed when this dedicated lifecycle is unavailable, and rejects stale,
    /// cancelled, pending, uncertain, swapped or unverified source evidence.
    async fn prepare_static_offering_reset(
        &self,
        _lease: &AiRunLease,
        _claim: &AiProviderSessionClaim,
        _request: &AiProviderStaticOfferingResetRequest,
    ) -> Result<
        (
            AiProviderSessionCleanupClaim,
            AiProviderSessionDeletionRequest,
        ),
        AiError,
    > {
        Err(AiError::RuntimeNotReady)
    }

    /// Mints a one-shot rebind only after the exact dedicated cleanup committed absence.
    ///
    /// This does not widen the generic pre-dispatch rebind reasons. The current lease,
    /// provider/model/selection, verified saved checkpoint and new offering must all still
    /// match, and [`Self::rebind_for_run`] rechecks them at its cursor-replacement CAS.
    ///
    /// # Errors
    /// Defaults closed and rejects unknown cleanup, obsolete fencing or altered evidence.
    async fn authorize_static_offering_rebind(
        &self,
        _lease: &AiRunLease,
        _cleanup: &AiProviderSessionCleanupClaim,
        _request: &AiProviderStaticOfferingResetRequest,
    ) -> Result<AiProviderSessionRebindAuthorization, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Reopens the SDK's exact confirmed-empty-thread cleanup after a definitely unstarted
    /// native image reservation denial. Ordinary deleted bindings gain no new rebind reason.
    /// The default refuses; the owning service repeats current access, the original completed
    /// checkpoint graph and exact absence generation before minting a dedicated authorization.
    ///
    /// # Errors
    /// Defaults closed and rejects an ordinary, missing, claimed, uncertain, stale or
    /// cancelled binding, or any different cleanup cause, owner, checkpoint or descriptor.
    async fn authorize_static_offering_budget_rebind(
        &self,
        _lease: &AiRunLease,
        _request: &AiProviderStaticOfferingResetRequest,
    ) -> Result<(AiProviderSessionRebindAuthorization, String), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Returns the current owner-visible binding shell, when one exists.
    ///
    /// Current principal, session, scope, and protection readiness are checked
    /// even though the cursor remains unopened. This method distinguishes a
    /// genuinely new session from a stale or incompatible binding; callers
    /// must never treat a mismatched existing row as permission to replace it.
    async fn inspect_for_run(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiProviderSessionBindingView>, AiError>;

    /// Classifies the exact planned provider session without exposing cursor
    /// material or requiring the host to infer replacement authority.
    ///
    /// The default preserves compatibility for alternate stores but never
    /// issues rebind authority. Durable stores that preserve deleted
    /// tombstones override this method and return a crate-owned
    /// [`AiProviderSessionRebindAuthorization`] only after validating exact
    /// provider absence and the current run fence.
    ///
    /// Durable implementations may atomically transition an incompatible
    /// active binding into cleanup while classifying it. That transition must
    /// validate the current run, owner, scope, descriptor/transcript plan, and
    /// retained cursor generation; it grants no replacement authority until
    /// exact provider absence is later recorded.
    ///
    /// # Errors
    ///
    /// Returns an error when the run fence, current principal/session access,
    /// provider descriptor, transcript prefix, or stored lifecycle evidence
    /// cannot be validated exactly.
    async fn disposition_for_run(
        &self,
        lease: &AiRunLease,
        planned: &AiProviderSessionTurnPlan,
    ) -> Result<AiProviderSessionRunDisposition, AiError> {
        match self.inspect_for_run(lease).await? {
            None => Ok(AiProviderSessionRunDisposition::New),
            Some(binding)
                if binding.state() == AiProviderSessionState::Active
                    && binding.descriptor() == planned.descriptor()
                    && binding.transcript_fingerprint() == planned.transcript_fingerprint() =>
            {
                Ok(AiProviderSessionRunDisposition::Resume(Box::new(binding)))
            }
            Some(binding) => Ok(AiProviderSessionRunDisposition::Unavailable(
                binding.state(),
            )),
        }
    }

    /// Binds an already-created empty provider session and claims it for the
    /// exact current run.
    async fn bind_for_run(
        &self,
        lease: &AiRunLease,
        request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError>;

    /// Replaces one exact deleted tombstone with an already-created empty
    /// provider session and claims it for the authorized run.
    ///
    /// The default denies so alternate stores do not acquire replacement
    /// semantics implicitly.
    ///
    /// # Errors
    ///
    /// Returns an error when current authority, the run fence, the
    /// crate-issued authorization, deleted generation, current replacement
    /// descriptor, transcript prefix, or protected replacement cursor is not
    /// exact.
    async fn rebind_for_run(
        &self,
        _lease: &AiRunLease,
        _authorization: AiProviderSessionRebindAuthorization,
        _request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Claims an existing active binding for an exact current run, expected
    /// provider/runtime identity, and host-planned canonical transcript.
    ///
    /// The transcript fingerprint must be derived from the same authoritative
    /// durable message/context watermark used to build the next provider
    /// request. A mismatch makes the retained cursor ineligible; it never
    /// causes the service to replay or infer missing content.
    async fn claim_for_run(
        &self,
        lease: &AiRunLease,
        expected: &AiProviderSessionDescriptor,
        expected_transcript_fingerprint: &str,
    ) -> Result<AiProviderSessionClaim, AiError>;

    /// Rehydrates current owner authority and opens the protected cursor for
    /// the exact still-current run claim.
    async fn open_for_run(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiOpenedProviderSession, AiError>;

    /// Renews the provider-session claim under the exact current run fence.
    async fn heartbeat(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiProviderSessionClaim, AiError>;

    /// Parks an exact completed provider-retained turn before the owning run
    /// releases its coordinator lease for a durable wait.
    ///
    /// The default denies. Implementations must require the exact current
    /// claim and already-durable `provider_turn_persisted` checkpoint and must
    /// fingerprint the complete provider-retained continuation. In-flight
    /// streams and synchronous dynamic-tool responders are not suspendable.
    async fn park_for_wait(
        &self,
        _lease: &AiRunLease,
        _request: AiProviderSessionWaitParkRequest,
    ) -> Result<AiProviderSessionParkedWait, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Confirms that the run lease was released into the exact durable wait
    /// graph after [`Self::park_for_wait`].
    ///
    /// Confirmation is idempotent only for the same opaque proof. It grants
    /// no provider authority and exposes no cursor.
    async fn confirm_parked_wait(
        &self,
        _parked: &AiProviderSessionParkedWait,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Quarantines one exact parked cursor after its durable wait handoff is
    /// known to have failed.
    async fn require_parked_wait_cleanup(
        &self,
        _parked: &AiProviderSessionParkedWait,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Quarantines the exact cursor when a wait-parking handoff is known to
    /// have failed but the caller cannot tell whether parking committed.
    ///
    /// The crate-owned request binds both the original claim and intended
    /// wait graph. Implementations may accept only the exact still-claimed
    /// binding or the exact unconfirmed parked binding produced by that
    /// request. This is a convergence boundary, not a generic state reset.
    async fn require_wait_handoff_cleanup(
        &self,
        _request: &AiProviderSessionWaitParkRequest,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Reclaims one confirmed parked cursor for the exact fresh run fence
    /// after its one-shot approval or subscription adoption remains linked.
    ///
    /// The service derives its crate-private authorization from durable state;
    /// callers cannot manufacture or replay it. After this transition, any
    /// failure before provider continuation must route the returned claim to
    /// [`Self::require_cleanup`].
    async fn reclaim_after_wait(
        &self,
        _lease: &AiRunLease,
    ) -> Result<AiProviderSessionClaim, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Advances the durable watermark only after exact protected assistant
    /// output persistence and canonical terminal run completion, then releases
    /// the binding for a future run.
    async fn commit_turn(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        commit: AiProviderSessionCommit,
    ) -> Result<AiProviderSessionBindingView, AiError>;

    /// Retains one exact binding across an interrupt the provider settled.
    ///
    /// This is the only path that releases a claim without an assistant
    /// message. It is admissible because a settled interrupt leaves the
    /// retained thread holding exactly the interrupted user prompt and no
    /// reply, which is what the durable transcript also records for a
    /// cancelled run. The implementation must therefore re-prove, from
    /// committed rows and inside the same transaction, that:
    ///
    /// - the caller's `settlement` reports [`AiRunInterruptSettlement::Settled`];
    /// - the binding is claimed by exactly this run, attempt, lease
    ///   generation, and claim owner, and the claim has not expired;
    /// - the run persisted no assistant message and no run checkpoint, so no
    ///   output of the interrupted turn is persisted or uncertainly persisted;
    ///   and
    /// - the durable input message is the exact next message after the
    ///   binding's watermark.
    ///
    /// It then advances the watermark to that input message, derives a new
    /// transcript fingerprint, and returns the binding to a resumable state
    /// with no claim. Anything short of the full proof must fail, and the
    /// caller must fall back to [`Self::require_cleanup_for_run`].
    ///
    /// The default denies, so an alternate store never acquires interrupt
    /// retention implicitly.
    ///
    /// [`AiRunInterruptSettlement::Settled`]: crate::AiRunInterruptSettlement::Settled
    ///
    /// # Errors
    ///
    /// Returns an error when settlement, the run fence, current
    /// principal/session access, claim ownership, durable output absence, or
    /// the transcript watermark cannot be validated exactly.
    async fn settle_interrupted_turn(
        &self,
        _lease: &AiRunLease,
        _settlement: crate::AiRunInterruptSettlement,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Gives back a claim whose adapter refused the turn without using the
    /// stored session.
    ///
    /// The caller must hold the adapter's typed
    /// [`ProviderError::RetainedSessionUnused`] from a
    /// [`AiProviderDispatchOutcome::RejectedBeforeDispatch`] outcome, must
    /// have released the turn's budget reservation, and must have taken
    /// `claim` from an idle binding with [`Self::claim_for_run`]. A claim that
    /// was bound, rebound or reclaimed after a wait for this run does not
    /// qualify. That statement is necessary, never sufficient. The
    /// implementation must re-prove, from committed rows and inside the same
    /// transaction, that:
    ///
    /// - the run still holds its current lease, is `Running` and has no
    ///   checkpoint;
    /// - the binding is claimed by exactly this claim, at the same generation
    ///   and row version, and the claim has not expired;
    /// - the application session is active and has the same owner and scope;
    /// - the run persisted no assistant message and no tool call, and has no
    ///   open budget reservation;
    /// - the run's input message is the last message of the session and the
    ///   exact next message after the binding's watermark; and
    /// - the binding has not expired.
    ///
    /// It then returns the binding to [`AiProviderSessionState::Active`] with
    /// no claim. The watermark, transcript fingerprint, claim generation and
    /// expiry times stay as they are, because the session received nothing.
    /// Anything short of the full proof must fail, and the caller must fall
    /// back to [`Self::require_cleanup`].
    ///
    /// The default denies, so an alternate store keeps cleaning up.
    ///
    /// [`ProviderError::RetainedSessionUnused`]: crate::ProviderError::RetainedSessionUnused
    /// [`AiProviderDispatchOutcome::RejectedBeforeDispatch`]: crate::AiProviderDispatchOutcome::RejectedBeforeDispatch
    ///
    /// # Errors
    ///
    /// Returns an error when any of the above cannot be validated exactly or
    /// the transition cannot be committed.
    async fn release_unused_claim(
        &self,
        _lease: &AiRunLease,
        _claim: &AiProviderSessionClaim,
        _reason: crate::AiProviderUnusedSessionReason,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Irreversibly removes a claim from reuse after cancellation, transport
    /// ambiguity, cursor rejection, policy drift, or another safe reason.
    async fn require_cleanup(
        &self,
        claim: &AiProviderSessionClaim,
        reason_code: &str,
    ) -> Result<(), AiError>;

    /// Invalidates the binding claimed by one exact run fence.
    ///
    /// This is [`Self::require_cleanup`] for a caller that observed durable
    /// cancellation or an unsettled interrupt and therefore never received the
    /// claim value — the claim is identified by the run fence itself. It must
    /// apply the same state transition and the same retained-thread
    /// invalidation disclosure event, so a user whose model context was reset
    /// still learns about it.
    ///
    /// The default denies rather than silently leaving a claimed binding to
    /// expire.
    ///
    /// # Errors
    ///
    /// Returns an error when no binding is claimed by the exact run fence, the
    /// reason code is unsafe, or the transition cannot be committed.
    async fn require_cleanup_for_run(
        &self,
        _lease: &AiRunLease,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Claims one expired, invalidated, or deletion-required binding.
    async fn claim_cleanup(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiProviderSessionCleanupClaim>, AiError>;

    /// Opens a cleanup cursor under an exact current maintenance protection
    /// policy. This does not grant provider deletion; the registered adapter
    /// still owns that boundary.
    async fn open_for_cleanup(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        policy: &crate::AiContentProtectionPolicy,
    ) -> Result<AiProviderSessionDeletionRequest, AiError>;

    /// Records exact provider absence, clears protected cursor material, and
    /// retains a private deleted-generation tombstone eligible only for the
    /// fenced disposition/rebind lifecycle.
    async fn complete_cleanup(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        proof: AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError>;

    /// Releases cleanup under bounded exponential retry backoff.
    ///
    /// The ORM applies a one-minute exponential floor capped by its maximum
    /// delay. Exhausting the retry budget retains the cursor in
    /// [`AiProviderSessionState::CleanupExhausted`] and stops automatic claims.
    async fn schedule_cleanup_retry(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        delay: Duration,
        reason_code: &str,
    ) -> Result<(), AiError>;
}
