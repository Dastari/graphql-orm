//! ORM-backed provider-session service definition, authorization helpers, and trait delegation.

use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use time::Duration;

use crate::AiOrmBackend;
use crate::orm_support::{map_orm, principal_identity, record_scope};
use crate::persistence::AiSessionRecord;
use crate::{
    AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, AiError, AiOpenedProviderSession, AiProviderSessionAbsenceProof,
    AiProviderSessionBindRequest, AiProviderSessionBindingView, AiProviderSessionClaim,
    AiProviderSessionCleanupClaim, AiProviderSessionCommit, AiProviderSessionDeletionRequest,
    AiProviderSessionDescriptor, AiProviderSessionLimits, AiProviderSessionParkedWait,
    AiProviderSessionRebindAuthorization, AiProviderSessionRunDisposition,
    AiProviderSessionService, AiProviderSessionTurnPlan, AiProviderSessionWaitParkRequest,
    AiRunLease, AiScope, AiSessionAction, AiSessionId,
};

/// Generated-ORM provider-session store with protected cursors and exact
/// run/session fencing.
pub struct OrmAiProviderSessionService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    pub(super) host_database: Database<AiOrmBackend>,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiProviderSessionLimits,
    pub(super) maximum_principal_age: Duration,
    /// Process-local resume offset for the legacy parked-wait fallback
    /// page. An optimisation only: cleanup progress never depends on it.
    pub(super) parked_scan_offset: Arc<std::sync::Mutex<usize>>,
}

impl OrmAiProviderSessionService {
    /// Creates a protected provider-session lifecycle.
    ///
    /// `maximum_principal_age` applies at every owner-authorized binding,
    /// claim, open, heartbeat, and commit boundary.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless the freshness
    /// bound is positive and at most one hour.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        clock: Arc<dyn Clock>,
        limits: AiProviderSessionLimits,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        if !maximum_principal_age.is_positive() || maximum_principal_age > Duration::hours(1) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider-session principal freshness".to_owned(),
            ));
        }
        Ok(Self {
            host_database,
            database,
            access_policy,
            protection_policy,
            content_protector,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            clock,
            limits,
            maximum_principal_age,
            parked_scan_offset: Arc::default(),
        })
    }

    /// Returns the underlying database for host-scheduled composition.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub const fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    pub(super) async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let current = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if current.reference() != reference
            || current.resolved_at() > now
            || now - current.resolved_at() >= self.maximum_principal_age
            || reference
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(current)
    }

    pub(super) async fn authorize_session(
        &self,
        principal: &AuthPrincipal,
        session: &AiSessionRecord,
    ) -> Result<AiScope, AiError> {
        let (kind, subject) = principal_identity(principal);
        if session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.state != "active"
            || session.deleted_at.is_some()
        {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(session);
        if !self
            .access_policy
            .can_access_session(principal, AiSessionId(session.id), AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .access_policy
                .can_access_scope(principal, &scope, AiSessionAction::Write)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(scope)
    }

    pub(super) async fn protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self.protection_policy.resolve(principal, scope).await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    pub(super) async fn load_owned_active_context(
        &self,
        lease: &AiRunLease,
    ) -> Result<(agql_auth::ResolvedPrincipal, AiSessionRecord, AiScope), AiError> {
        let current = self.resolve_current(lease.principal_reference()).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let scope = self
            .authorize_session(current.principal(), &session)
            .await?;
        Ok((current, session, scope))
    }
}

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
