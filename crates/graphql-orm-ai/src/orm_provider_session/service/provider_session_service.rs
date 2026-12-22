//! [`AiProviderSessionService`] trait delegation for [`OrmAiProviderSessionService`].

use async_trait::async_trait;
use time::Duration;

use super::OrmAiProviderSessionService;
use crate::{
    AiContentProtectionPolicy, AiError, AiOpenedProviderSession, AiProviderSessionAbsenceProof,
    AiProviderSessionBindRequest, AiProviderSessionBindingView, AiProviderSessionClaim,
    AiProviderSessionCleanupClaim, AiProviderSessionCommit, AiProviderSessionDeletionRequest,
    AiProviderSessionDescriptor, AiProviderSessionParkedWait, AiProviderSessionRebindAuthorization,
    AiProviderSessionRunDisposition, AiProviderSessionService, AiProviderSessionTurnPlan,
    AiProviderSessionWaitParkRequest, AiRunLease,
};

#[async_trait]
impl AiProviderSessionService for OrmAiProviderSessionService {
    async fn prepare_static_offering_reset(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        request: &crate::AiProviderStaticOfferingResetRequest,
    ) -> Result<
        (
            AiProviderSessionCleanupClaim,
            AiProviderSessionDeletionRequest,
        ),
        AiError,
    > {
        crate::orm_support::heap_future(|| {
            self.prepare_static_offering_reset_inner(lease, claim, request)
        })
        .await
    }

    async fn authorize_static_offering_rebind(
        &self,
        lease: &AiRunLease,
        cleanup: &AiProviderSessionCleanupClaim,
        request: &crate::AiProviderStaticOfferingResetRequest,
    ) -> Result<AiProviderSessionRebindAuthorization, AiError> {
        crate::orm_support::heap_future(|| {
            self.authorize_static_offering_rebind_inner(lease, cleanup, request)
        })
        .await
    }

    async fn authorize_static_offering_budget_rebind(
        &self,
        lease: &AiRunLease,
        request: &crate::AiProviderStaticOfferingResetRequest,
    ) -> Result<(AiProviderSessionRebindAuthorization, String), AiError> {
        crate::orm_support::heap_future(|| {
            self.authorize_static_offering_budget_rebind_inner(lease, request)
        })
        .await
    }

    async fn inspect_for_run(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiProviderSessionBindingView>, AiError> {
        self.inspect_for_run_inner(lease).await
    }

    async fn disposition_for_run(
        &self,
        lease: &AiRunLease,
        planned: &AiProviderSessionTurnPlan,
    ) -> Result<AiProviderSessionRunDisposition, AiError> {
        self.disposition_for_run_inner(lease, planned).await
    }

    async fn bind_for_run(
        &self,
        lease: &AiRunLease,
        request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.bind_for_run_inner(lease, request).await
    }

    async fn rebind_for_run(
        &self,
        lease: &AiRunLease,
        authorization: AiProviderSessionRebindAuthorization,
        request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.rebind_for_run_inner(lease, authorization, request)
            .await
    }

    async fn claim_for_run(
        &self,
        lease: &AiRunLease,
        expected: &AiProviderSessionDescriptor,
        expected_transcript_fingerprint: &str,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.claim_for_run_inner(lease, expected, expected_transcript_fingerprint)
            .await
    }

    async fn open_for_run(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiOpenedProviderSession, AiError> {
        self.open_for_run_inner(lease, claim).await
    }

    async fn heartbeat(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.heartbeat_inner(lease, claim).await
    }

    async fn park_for_wait(
        &self,
        lease: &AiRunLease,
        request: AiProviderSessionWaitParkRequest,
    ) -> Result<AiProviderSessionParkedWait, AiError> {
        self.park_for_wait_inner(lease, request).await
    }

    async fn confirm_parked_wait(
        &self,
        parked: &AiProviderSessionParkedWait,
    ) -> Result<(), AiError> {
        self.confirm_parked_wait_inner(parked).await
    }

    async fn require_parked_wait_cleanup(
        &self,
        parked: &AiProviderSessionParkedWait,
        reason_code: &str,
    ) -> Result<(), AiError> {
        self.require_parked_wait_cleanup_inner(parked, reason_code)
            .await
    }

    async fn require_wait_handoff_cleanup(
        &self,
        request: &AiProviderSessionWaitParkRequest,
        reason_code: &str,
    ) -> Result<(), AiError> {
        self.require_wait_handoff_cleanup_inner(request, reason_code)
            .await
    }

    async fn reclaim_after_wait(
        &self,
        lease: &AiRunLease,
    ) -> Result<AiProviderSessionClaim, AiError> {
        self.reclaim_after_wait_inner(lease).await
    }

    async fn commit_turn(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        commit: AiProviderSessionCommit,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        self.commit_turn_inner(lease, claim, commit).await
    }

    async fn settle_interrupted_turn(
        &self,
        lease: &AiRunLease,
        settlement: crate::AiRunInterruptSettlement,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        self.settle_interrupted_turn_inner(lease, settlement).await
    }

    async fn release_unused_claim(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        reason: crate::AiProviderUnusedSessionReason,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        self.release_unused_claim_inner(lease, claim, reason).await
    }

    async fn require_cleanup(
        &self,
        claim: &AiProviderSessionClaim,
        reason_code: &str,
    ) -> Result<(), AiError> {
        self.require_cleanup_inner(claim, reason_code).await
    }

    async fn require_cleanup_for_run(
        &self,
        lease: &AiRunLease,
        reason_code: &str,
    ) -> Result<(), AiError> {
        self.require_cleanup_for_run_inner(lease, reason_code).await
    }

    async fn claim_cleanup(
        &self,
        worker_id: &str,
    ) -> Result<Option<AiProviderSessionCleanupClaim>, AiError> {
        self.claim_cleanup_inner(worker_id).await
    }

    async fn open_for_cleanup(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        policy: &AiContentProtectionPolicy,
    ) -> Result<AiProviderSessionDeletionRequest, AiError> {
        self.open_for_cleanup_inner(claim, policy).await
    }

    async fn complete_cleanup(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        proof: AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError> {
        self.complete_cleanup_inner(claim, proof).await
    }

    async fn schedule_cleanup_retry(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        delay: Duration,
        reason_code: &str,
    ) -> Result<(), AiError> {
        self.schedule_cleanup_retry_inner(claim, delay, reason_code)
            .await
    }
}
