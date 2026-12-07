//! ORM-backed canonical-preview approval and one-shot consumption lifecycle.

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::retry_transaction;
use crate::orm_support::{
    content_context, map_orm, map_transaction, page_input, principal_identity, record_scope,
};
use crate::persisted_state::ToolCallState;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use agql_auth::{
    AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference, RecentMfaPolicy,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{
    AiMutationExecutionPolicy, ConditionalUpdateOutcome, TransactionMode,
};
use graphql_orm::graphql::pagination::{KeysetConnectionInput, ValidatedKeysetConnection};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::orm_runs::{
    PreparedApprovalConsumption, PreparedApprovalProviderWait, PreparedApprovalRequest,
    PreparedApprovalWaitCancellation, PreparedApprovalWaitOutcome,
    PreparedApprovalWaitReconciliation, PreparedToolLifecycleEvent, coordinator_checkpoint_hash,
    validate_worker_id,
};
use crate::persistence::*;
use crate::{
    AiApprovalAccessEvidence, AiApprovalAccessPolicy, AiApprovalAction, AiApprovalBinding,
    AiApprovalConnection, AiApprovalDecision, AiApprovalEdge, AiApprovalGrant, AiApprovalId,
    AiApprovalService, AiApprovalState, AiApprovalView, AiCanonicalActionPreview,
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiError,
    AiRunId, AiRunLease, AiScope, AiSessionId, AiSessionWakeup, AiToolCatalog, AiToolId,
    AiToolOperationDomain, AiToolOperationKind, AiToolRisk, ConsumedAiApproval,
    ContentProtectionContext, DecideAiApprovalInput, OrmAiRunService, ProtectedContentEnvelope,
    RevokeAiApprovalInput, ToolMaturity,
};

/// Default cap on the lifetime of one approval: 24 hours from its creation.
///
/// A host changes it with [`AiApprovalServiceLimits::new`], up to
/// [`AI_APPROVAL_LIFETIME_CEILING`].
pub const AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME: Duration = Duration::hours(24);

/// Largest approval-lifetime cap a host may configure: seven days.
///
/// An approval is a one-shot authorization of one previewed action. The
/// preview and its resource versions go stale, so no configuration may keep
/// an approval decidable for longer than this.
pub const AI_APPROVAL_LIFETIME_CEILING: Duration = Duration::days(7);

/// Stored tool-call risk that forces step-up authentication on its approval.
const HIGH_IMPACT_RISK: &str = "high_impact";
const APPROVAL_BATCH_LOOKUP_SIZE: usize = 200;

/// Deployment-owned approval freshness, lifetime, and preview bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApprovalServiceLimits {
    maximum_principal_age: Duration,
    maximum_approval_lifetime: Duration,
}

impl AiApprovalServiceLimits {
    /// Creates validated approval-service limits.
    ///
    /// `maximum_approval_lifetime` caps the expiry a new approval may be
    /// given, measured from the moment it is requested. A request for a later
    /// expiry is refused. The default is
    /// [`AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME`]. The cap is applied when an
    /// approval is requested: an approval that is already pending keeps its
    /// recorded expiry, and
    /// [`AiApprovalWaitReconciliationLimits::maximum_pending_duration`]
    /// separately closes waits by age.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both durations are
    /// positive and the approval lifetime is at most
    /// [`AI_APPROVAL_LIFETIME_CEILING`].
    pub fn new(
        maximum_principal_age: Duration,
        maximum_approval_lifetime: Duration,
    ) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive()
            || !maximum_approval_lifetime.is_positive()
            || maximum_approval_lifetime > AI_APPROVAL_LIFETIME_CEILING
        {
            return Err(AiError::InvalidConfiguration(
                "invalid approval-service limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
            maximum_approval_lifetime,
        })
    }

    /// Configured cap on the lifetime of one approval.
    pub const fn maximum_approval_lifetime(&self) -> Duration {
        self.maximum_approval_lifetime
    }
}

impl Default for AiApprovalServiceLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::seconds(60),
            maximum_approval_lifetime: AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME,
        }
    }
}

/// Current deployment decision for one still-live approval wait.
///
/// This value proves only that the deployment's current wait policy was
/// evaluated. It is not approval authority and cannot authorize resolver or
/// provider execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiApprovalWaitPolicyDecision {
    continue_waiting: bool,
    policy_version: String,
}

impl AiApprovalWaitPolicyDecision {
    /// Allows the exact pending or approved wait to remain parked.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, overlong, or
    /// control-character-bearing policy version.
    pub fn continue_waiting(policy_version: impl Into<String>) -> Result<Self, AiError> {
        Self::new(true, policy_version.into())
    }

    /// Cancels the parked wait under current deployment policy.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty, overlong, or
    /// control-character-bearing policy version.
    pub fn cancel(policy_version: impl Into<String>) -> Result<Self, AiError> {
        Self::new(false, policy_version.into())
    }

    /// Returns whether the wait may remain parked.
    pub const fn may_continue(&self) -> bool {
        self.continue_waiting
    }

    /// Returns the current deployment policy version.
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }

    fn new(continue_waiting: bool, policy_version: String) -> Result<Self, AiError> {
        if policy_version.trim().is_empty()
            || policy_version.len() > 1_024
            || policy_version.chars().any(char::is_control)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid approval-wait policy version".to_owned(),
            ));
        }
        Ok(Self {
            continue_waiting,
            policy_version,
        })
    }
}

/// Safe current context presented to approval-wait policy.
///
/// The context carries identifiers and durable state only. It contains no
/// approval preview, protected arguments, result content, or credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiApprovalWaitPolicyContext {
    scope: AiScope,
    session_id: AiSessionId,
    run_id: AiRunId,
    approval_id: AiApprovalId,
    approval_state: AiApprovalState,
}

impl AiApprovalWaitPolicyContext {
    /// Returns the exact scope of the parked run.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Returns the owning session identifier.
    pub const fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Returns the parked run identifier.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Returns the exact approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Returns the durable approval state observed by the worker.
    pub const fn approval_state(&self) -> AiApprovalState {
        self.approval_state
    }
}

/// Deployment-owned current policy for live approval waits.
///
/// Implementations must evaluate current scope and principal authority. A
/// positive result only keeps a wait parked; it never resumes, consumes, or
/// executes the approved action.
#[async_trait]
pub trait AiApprovalWaitReconciliationPolicy: Send + Sync {
    /// Evaluates whether one exact pending or approved wait may remain parked.
    async fn evaluate_wait(
        &self,
        principal: &AuthPrincipal,
        context: &AiApprovalWaitPolicyContext,
    ) -> Result<AiApprovalWaitPolicyDecision, AiError>;
}

/// Deployment bounds for one approval-wait reconciliation pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApprovalWaitReconciliationLimits {
    maximum_principal_age: Duration,
    maximum_pending_duration: Duration,
    maximum_candidate_scan: usize,
}

impl AiApprovalWaitReconciliationLimits {
    /// Creates validated reconciliation bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless both durations are
    /// positive and the scan bound is in `1..=256`.
    pub fn new(
        maximum_principal_age: Duration,
        maximum_pending_duration: Duration,
        maximum_candidate_scan: usize,
    ) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive()
            || !maximum_pending_duration.is_positive()
            || !(1..=256).contains(&maximum_candidate_scan)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid approval-wait reconciliation limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
            maximum_pending_duration,
            maximum_candidate_scan,
        })
    }

    /// Returns the maximum accepted age of a rehydrated principal.
    pub const fn maximum_principal_age(&self) -> Duration {
        self.maximum_principal_age
    }

    /// Returns the hard deployment cutoff for a parked wait.
    pub const fn maximum_pending_duration(&self) -> Duration {
        self.maximum_pending_duration
    }

    /// Returns the maximum runs inspected by one pass.
    pub const fn maximum_candidate_scan(&self) -> usize {
        self.maximum_candidate_scan
    }
}

impl Default for AiApprovalWaitReconciliationLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::seconds(60),
            maximum_pending_duration: Duration::hours(24),
            maximum_candidate_scan: 64,
        }
    }
}

/// Bounded outcome counts from one approval-wait reconciliation pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AiApprovalWaitReconciliationReport {
    /// Runs cancelled after explicit denial.
    pub cancelled_denied: usize,
    /// Runs cancelled after explicit revocation.
    pub cancelled_revoked: usize,
    /// Runs cancelled after approval or deployment expiry.
    pub cancelled_expired: usize,
    /// Runs cancelled by current deployment policy.
    pub cancelled_policy: usize,
    /// Runs cancelled because their stored principal reference is a legacy
    /// delegated or sessionless credential's, without resolving it.
    pub cancelled_delegated: usize,
    /// Malformed waits closed for operator recovery.
    pub recovery_required: usize,
    /// Current valid waits left parked.
    pub still_waiting: usize,
    /// Candidates concurrently changed before the transactional decision.
    pub raced: usize,
    /// Candidates skipped because their current authority, protection, state,
    /// or persistence operation could not be verified. They grant no authority.
    pub skipped: usize,
}

/// Result of parking a fenced run on one exact approval.
#[derive(Clone, Debug)]
pub struct AiRequestedApproval {
    approval_id: AiApprovalId,
    lease: AiRunLease,
}

impl AiRequestedApproval {
    /// Pending approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Waiting-approval fence proof.
    ///
    /// Stateless waits retain their renewed active lease. Retained-provider
    /// waits have atomically released the ordinary lease; this value carries
    /// only the exact source attempt and latest parked checkpoint for the
    /// confirmation handoff and cannot authorize another run mutation.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result and returns its waiting fence proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}

/// Result proving one-shot approval consumption and the renewed running fence.
#[derive(Clone, Debug)]
pub struct AiConsumedApproval {
    approval: ConsumedAiApproval,
    lease: AiRunLease,
}

impl AiConsumedApproval {
    /// Opaque exact consumption proof.
    pub fn approval(&self) -> &ConsumedAiApproval {
        &self.approval
    }

    /// Renewed running lease.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the result into its proof and lease.
    pub fn into_parts(self) -> (ConsumedAiApproval, AiRunLease) {
        (self.approval, self.lease)
    }
}

/// Protected approval lifecycle using generated ORM APIs only.
///
/// Request methods refuse a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`] before any read or write: resolving
/// such a credential would yield the full user behind it.
#[derive(Clone)]
pub struct OrmAiApprovalService {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    run_service: OrmAiRunService,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    access_policy: Arc<dyn AiApprovalAccessPolicy>,
    tool_catalog: Arc<AiToolCatalog>,
    recent_mfa_policy: RecentMfaPolicy,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    clock: Arc<dyn Clock>,
    limits: AiApprovalServiceLimits,
    principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
}

impl OrmAiApprovalService {
    /// Creates a fail-closed approval lifecycle.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: Database<AiOrmBackend>,
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiApprovalAccessPolicy>,
        tool_catalog: Arc<AiToolCatalog>,
        recent_mfa_policy: RecentMfaPolicy,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            access_policy,
            tool_catalog,
            recent_mfa_policy,
            protection_policy,
            content_protector,
            clock,
            limits: AiApprovalServiceLimits::default(),
            principal_projection: None,
        }
    }

    /// Stamps the host's verified namespace into the reference this service
    /// resolves for each caller. Must match the projection installed on the
    /// session service. Without it the reference is `principal.reference()`.
    #[must_use]
    pub fn with_principal_projection(
        mut self,
        projection: Arc<crate::AiPrincipalProjection>,
    ) -> Self {
        self.principal_projection = Some(projection);
        self
    }

    /// Overrides deployment-owned hard limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiApprovalServiceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the ORM database handle for host schema wiring.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// Persists a pending approval and atomically parks the exact current run
    /// and tool call in `WaitingApproval`.
    ///
    /// The preview and binding must be rebuilt by server-owned code. Model
    /// prose is never an approval preview.
    ///
    /// # Errors
    ///
    /// Fails closed for a stale principal/fence, mismatched binding/tool call,
    /// invalid expiry, denied access, unavailable protection, or persistence
    /// ambiguity.
    pub async fn request_approval(
        &self,
        lease: &AiRunLease,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_with_id(
            lease,
            AiApprovalId::new(),
            binding,
            preview,
            expires_at,
            recent_mfa_required,
        )
        .await
    }

    pub(crate) async fn request_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_inner(
            lease,
            approval_id,
            binding,
            preview,
            expires_at,
            recent_mfa_required,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request_parked_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: &crate::AiProviderSessionParkedWait,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_inner(
            lease,
            approval_id,
            binding,
            preview,
            expires_at,
            recent_mfa_required,
            Some(parked),
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request_prepared_native_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: &crate::AiProviderSessionParkedWait,
        candidate_id: crate::AiToolCallId,
    ) -> Result<AiRequestedApproval, AiError> {
        crate::orm_support::heap_future(|| {
            self.request_approval_inner(
                lease,
                approval_id,
                binding,
                preview,
                expires_at,
                recent_mfa_required,
                Some(parked),
                Some(candidate_id),
            )
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_approval_inner(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        native_candidate: Option<crate::AiToolCallId>,
    ) -> Result<AiRequestedApproval, AiError> {
        if approval_id.0.is_nil() {
            return Err(AiError::InvalidInput(
                "approval identity is invalid".to_owned(),
            ));
        }
        binding.validate(&preview)?;
        if binding.session_id != lease.session_id()
            || binding.principal_reference_fingerprint
                != AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        validate_binding_fields(&binding)?;
        let now = canonical_second(self.clock.now());
        let expires_at = canonical_second(expires_at);
        if expires_at <= now || expires_at - now > self.limits.maximum_approval_lifetime {
            return Err(AiError::InvalidInput(
                "approval expiry is invalid".to_owned(),
            ));
        }
        let resolved =
            crate::orm_support::heap_future(|| self.resolve_current(lease.principal_reference()))
                .await?;
        if native_candidate.is_some_and(|id| id != binding.tool_call_id)
            || (native_candidate.is_some() && parked.is_none())
        {
            return Err(AiError::Conflict);
        }
        let high_impact = crate::orm_support::heap_future(|| {
            self.require_registered_binding(
                lease,
                &binding,
                if native_candidate.is_some() {
                    "approval_prepared"
                } else {
                    "executing"
                },
            )
        })
        .await?;
        // A caller may add step-up to any approval but can never waive it for
        // a HighImpact tool call.
        let recent_mfa_required = recent_mfa_required || high_impact;
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Request,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let evidence = AiApprovalAccessEvidence::from_binding(approval_id, &binding, &preview);
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_bound_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Request,
                &evidence,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let protection = crate::orm_support::heap_future(|| {
            self.protection_policy(resolved.principal(), &binding.scope)
        })
        .await?;
        let canonical_resources = canonical_resources(&binding.resources);
        let canonical_preview = canonical_preview(&preview);
        let protected_resources = self
            .protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_resource_bindings",
                    &binding.scope,
                ),
                serde_json::to_value(&canonical_resources)
                    .map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let protected_preview = self
            .protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_action_preview",
                    &binding.scope,
                ),
                serde_json::to_value(&canonical_preview).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let protected_event = crate::orm_support::heap_future(|| {
            self.protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &binding.scope,
                ),
                serde_json::json!({
                    "approvalId": approval_id.0,
                    "toolCallId": binding.tool_call_id.0,
                    "state": "pending",
                    "previewHash": binding.preview_hash
                }),
            )
        })
        .await?;
        let (owner_kind, owner_subject) = principal_identity(resolved.principal());
        let binding_hash = binding.stable_hash();
        let parked_provider_wait = match parked {
            Some(parked) => Some(
                crate::orm_support::heap_future(|| {
                    self.prepare_parked_provider_wait(
                        lease,
                        approval_id,
                        binding.tool_call_id,
                        &binding.scope,
                        parked,
                        &protection,
                        native_candidate.is_some(),
                    )
                })
                .await?,
            ),
            None => None,
        };
        let prepared = PreparedApprovalRequest {
            id: approval_id.0,
            tool_call_id: binding.tool_call_id.0,
            principal_subject: resolved.principal().subject().to_owned(),
            principal_reference_fingerprint: binding.principal_reference_fingerprint,
            delegated_actor_subject: binding.delegated_actor_subject,
            delegation_reference: binding.delegation_reference,
            argument_hash: binding.argument_hash,
            tool_fingerprint: binding.tool_fingerprint,
            binding_hash,
            execution_target_id: binding.operation.target_id.as_str().to_owned(),
            target_schema_fingerprint: binding.operation.schema_fingerprint,
            operation_name: binding.operation.operation_name,
            operation_document_hash: binding.operation.document_hash,
            result_projection_fingerprint: binding.operation.result_projection_fingerprint,
            disclosure_schema_fingerprint: binding.operation.disclosure_schema_fingerprint,
            policy_version: binding.policy_version,
            authorization_state_digest: binding.authorization_state_digest,
            protected_resource_bindings: protected_resources,
            protected_action_preview: protected_preview,
            action_preview_hash: binding.preview_hash,
            recent_mfa_required,
            expires_at: expires_at.unix_timestamp(),
            event_id,
            protected_event,
            correlation_id: approval_id.0.to_string(),
            expected_owner_principal_kind: owner_kind,
            expected_owner_subject: owner_subject.to_owned(),
            expected_scope_kind: binding.scope.kind,
            expected_scope_id: binding.scope.id,
            expected_tenant_id: binding.scope.tenant_id,
            parked_provider_wait,
        };
        let lease = if let Some(candidate_id) = native_candidate {
            crate::orm_support::heap_future(|| {
                self.run_service
                    .request_prepared_native_approval(lease, prepared, candidate_id)
            })
            .await?
        } else {
            crate::orm_support::heap_future(|| self.run_service.request_approval(lease, prepared))
                .await?
        };
        Ok(AiRequestedApproval { approval_id, lease })
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_parked_provider_wait(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: crate::AiToolCallId,
        scope: &AiScope,
        parked: &crate::AiProviderSessionParkedWait,
        protection: &AiContentProtectionPolicy,
        native: bool,
    ) -> Result<PreparedApprovalProviderWait, AiError> {
        if parked.wait() != crate::AiProviderSessionWaitIdentity::approval(approval_id)
            || parked.source_run_id != lease.run_id()
            || parked.source_attempt_id != lease.attempt_id()
            || parked.source_run_lease_generation != lease.lease_generation()
            || lease.latest_checkpoint_id() != Some(parked.source_checkpoint_id)
        {
            return Err(AiError::Conflict);
        }
        let source =
            AiRunCheckpointRecord::find_by_id(&self.database, &parked.source_checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        let reservation_id = source.budget_reservation_id.ok_or(AiError::Conflict)?;
        let reservation = AiBudgetReservationRecord::find_by_id(&self.database, &reservation_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        if source.run_id != lease.run_id().0
            || source.attempt_id != lease.attempt_id()
            || source.lease_generation != lease.lease_generation()
            || source.checkpoint_kind
                != if native {
                    "native_approval_provider_turn_persisted"
                } else {
                    "provider_turn_persisted"
                }
            || source.checkpoint_hash != parked.source_checkpoint_fingerprint
            || reservation.run_id != lease.run_id().0
            || reservation.attempt_id != lease.attempt_id()
            || reservation.lease_generation != lease.lease_generation()
            || reservation.state != "committed"
        {
            return Err(AiError::Conflict);
        }
        let parked_checkpoint_id = Uuid::new_v4();
        let plaintext = serde_json::json!({
            "formatVersion": 1,
            "kind": "approval_wait_parked",
            "approvalId": approval_id.0,
            "toolCallId": tool_call_id.0,
            "sourceCheckpointId": source.id,
            "sourceCheckpointFingerprint": source.checkpoint_hash,
            "providerSessionBindingId": parked.binding_id,
            "providerSessionParkGeneration": parked.park_generation,
            "providerSessionContinuationFingerprint": parked.continuation_fingerprint,
        });
        let protected_parked_checkpoint = self
            .protect_value(
                protection,
                content_context(
                    "graphql_orm_ai_run_checkpoints",
                    parked_checkpoint_id,
                    "protected_state",
                    scope,
                ),
                plaintext,
            )
            .await?;
        let parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            parked_checkpoint_id,
            "approval_wait_parked",
            &reservation.provider_kind,
            &reservation.provider_model,
            source.provider_response_id.as_deref(),
            reservation_id,
            &protected_parked_checkpoint,
        )?;
        Ok(PreparedApprovalProviderWait {
            source_checkpoint_id: source.id,
            source_checkpoint_fingerprint: source.checkpoint_hash,
            parked_checkpoint_id,
            parked_checkpoint_fingerprint,
            protected_parked_checkpoint,
            provider_kind: reservation.provider_kind,
            provider_model: reservation.provider_model,
            provider_response_id: source.provider_response_id,
            budget_reservation_id: reservation_id,
        })
    }

    /// Atomically consumes an approved grant and returns the run to `Running`.
    ///
    /// The caller must build the binding and canonical preview again from
    /// current server-owned policy/resource state. After this call, ordinary
    /// resolver authorization must still run freshly before any side effect.
    ///
    /// # Errors
    ///
    /// Fails closed for expired/revoked/mismatched/already-consumed approval,
    /// stale principal/fence, changed policy/resource/preview binding, denied
    /// access, unavailable protection, or persistence ambiguity.
    pub async fn consume_approval(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: &AiApprovalBinding,
        preview: &AiCanonicalActionPreview,
    ) -> Result<AiConsumedApproval, AiError> {
        binding.validate(preview)?;
        validate_binding_fields(binding)?;
        if binding.session_id != lease.session_id()
            || binding.principal_reference_fingerprint
                != AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        let now = canonical_second(self.clock.now());
        let resolved =
            crate::orm_support::heap_future(|| self.resolve_current(lease.principal_reference()))
                .await?;
        crate::orm_support::heap_future(|| {
            self.require_registered_binding(lease, binding, ToolCallState::WaitingApproval.as_str())
        })
        .await?;
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Consume,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let record = AiApprovalRecord::find_by_id(&self.database, &approval_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if !record_matches_binding(&record, binding, preview)
            || record.principal_subject != resolved.principal().subject()
        {
            return Err(AiError::Forbidden);
        }
        let decided_at = record.decided_at.ok_or(AiError::Forbidden)?;
        let grant = AiApprovalGrant {
            id: approval_id,
            binding_hash: record.binding_hash.clone(),
            approver_subject: record.approver_subject.clone().ok_or(AiError::Forbidden)?,
            state: parse_state(&record.state)?,
            approved_at: OffsetDateTime::from_unix_timestamp(decided_at)
                .map_err(|_| AiError::PersistenceFailed)?,
            expires_at: OffsetDateTime::from_unix_timestamp(record.expires_at)
                .map_err(|_| AiError::PersistenceFailed)?,
        };
        let authorized = grant.authorize(binding, now)?;
        let protection = crate::orm_support::heap_future(|| {
            self.protection_policy(resolved.principal(), &binding.scope)
        })
        .await?;
        let stored_preview = self
            .open_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_action_preview",
                    &binding.scope,
                ),
                record
                    .protected_action_preview
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?;
        let stored_resources = self
            .open_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_resource_bindings",
                    &binding.scope,
                ),
                record
                    .protected_resource_bindings
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?;
        if stored_preview
            != serde_json::to_value(canonical_preview(preview))
                .map_err(|_| AiError::PersistenceFailed)?
            || stored_resources
                != serde_json::to_value(canonical_resources(&binding.resources))
                    .map_err(|_| AiError::PersistenceFailed)?
        {
            return Err(AiError::Forbidden);
        }
        let evidence = AiApprovalAccessEvidence::from_binding(approval_id, binding, preview);
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_bound_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Consume,
                &evidence,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let event_id = Uuid::new_v4();
        let protected_event = crate::orm_support::heap_future(|| {
            self.protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &binding.scope,
                ),
                serde_json::json!({
                    "approvalId": approval_id.0,
                    "toolCallId": binding.tool_call_id.0,
                    "state": "consumed"
                }),
            )
        })
        .await?;
        let call = AiToolCallRecord::find_by_id(&self.database, &binding.tool_call_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .filter(|call| {
                call.run_id == lease.run_id().0
                    && call.state == ToolCallState::WaitingApproval.as_str()
            })
            .ok_or(AiError::Forbidden)?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = serde_json::json!({
            "toolCallId": binding.tool_call_id.0,
            "runId": lease.run_id().0,
            "toolId": call.tool_id,
        });
        let protected_started_event = crate::orm_support::heap_future(|| {
            self.protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &binding.scope,
                ),
                started_payload.clone(),
            )
        })
        .await?;
        let protected_started_inbox_event = crate::orm_support::heap_future(|| {
            self.protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &binding.scope,
                ),
                started_payload,
            )
        })
        .await?;
        let (owner_kind, owner_subject) = principal_identity(resolved.principal());
        let prepared = PreparedApprovalConsumption {
            approval_id: approval_id.0,
            tool_call_id: binding.tool_call_id.0,
            binding_hash: binding.stable_hash(),
            expected_approval_version: record.row_version,
            event_id,
            protected_event,
            started_event: PreparedToolLifecycleEvent {
                event_id: started_event_id,
                inbox_event_id: started_inbox_event_id,
                protected_event: protected_started_event,
                protected_inbox_event: protected_started_inbox_event,
            },
            correlation_id: approval_id.0.to_string(),
            expected_owner_principal_kind: owner_kind,
            expected_owner_subject: owner_subject.to_owned(),
            expected_scope_kind: binding.scope.kind.clone(),
            expected_scope_id: binding.scope.id.clone(),
            expected_tenant_id: binding.scope.tenant_id.clone(),
        };
        let lease =
            crate::orm_support::heap_future(|| self.run_service.consume_approval(lease, prepared))
                .await?;
        Ok(AiConsumedApproval {
            approval: ConsumedAiApproval::new(authorized, now),
            lease,
        })
    }

    async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let resolved = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let checked_at = self.clock.now();
        if resolved.resolved_at() > checked_at
            || checked_at - resolved.resolved_at() > self.limits.maximum_principal_age
            || resolved.reference() != reference
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(resolved)
    }

    async fn require_registered_binding(
        &self,
        lease: &AiRunLease,
        binding: &AiApprovalBinding,
        expected_state: &str,
    ) -> Result<bool, AiError> {
        let call = AiToolCallRecord::find_by_id(&self.database, &binding.tool_call_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let tool_id = AiToolId::parse(call.tool_id.clone())?;
        let mut high_impact = call.risk == HIGH_IMPACT_RISK;
        if call.run_id != lease.run_id().0
            || call.lease_generation != lease.lease_generation()
            || call.state != expected_state
            || call.argument_hash != binding.argument_hash
            || call.tool_fingerprint != binding.tool_fingerprint
        {
            return Err(AiError::Forbidden);
        }
        if let Some(descriptor) = self.tool_catalog.descriptor(&tool_id) {
            if descriptor.fingerprint != binding.tool_fingerprint
                || descriptor.graphql_contract.as_ref() != Some(&binding.operation)
                || descriptor.operation_kind != AiToolOperationKind::Mutation
                || descriptor.operation_domain != AiToolOperationDomain::Application
                || ((descriptor.maturity != ToolMaturity::SupervisedWrite
                    || descriptor.approval != crate::AiApprovalRule::OneShot)
                    && !crate::runtime::is_automatic_application_mutation(descriptor))
                || matches!(
                    descriptor.risk,
                    AiToolRisk::ReadOnly | AiToolRisk::Proposal | AiToolRisk::Secret
                )
            {
                return Err(AiError::Forbidden);
            }
            // The registered descriptor is authoritative even if the stored
            // call row recorded a lower risk.
            high_impact |= descriptor.risk == AiToolRisk::HighImpact;
            return Ok(high_impact);
        }
        let capability = self
            .tool_catalog
            .mutation_capability(&tool_id)
            .ok_or(AiError::Forbidden)?;
        let semantic = binding
            .operation
            .semantic_operation()
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != binding.tool_fingerprint
            || capability.execution_policy() != AiMutationExecutionPolicy::ApprovalRequired
            || capability.target_id() != &binding.operation.target_id
            || capability.finished_schema_fingerprint() != binding.operation.schema_fingerprint
            || capability.semantic_catalog_fingerprint() != semantic.catalog_fingerprint()
            || capability.semantic_operation_fingerprint() != semantic.operation_fingerprint()
            || capability.field_name() != semantic.field_name()
            || semantic.kind().graphql_orm_kind()
                != graphql_orm::graphql::orm::GraphqlOperationKind::Mutation
        {
            return Err(AiError::Forbidden);
        }
        Ok(high_impact)
    }

    async fn current_request_principal(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<AuthPrincipal, AiError> {
        Ok(self
            .resolve_current(&crate::principal_projection::request_admission_reference(
                self.principal_projection.as_deref(),
                principal,
            )?)
            .await?
            .into_principal())
    }

    fn require_recent_mfa(&self, principal: &AuthPrincipal) -> Result<(), AiError> {
        let user = principal.as_user().ok_or(AiError::RecentMfaRequired)?;
        self.recent_mfa_policy
            .evaluate(user, self.clock.as_ref())
            .map_err(|_| AiError::RecentMfaRequired)
    }

    async fn protection_policy(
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

    async fn protect_value(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(policy, &context, value)
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    async fn open_value(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.content_protector
            .open(policy, &context, &envelope)
            .await
            .map_err(map_protection)
    }

    async fn retained_access_evidence(
        &self,
        record: &AiApprovalRecord,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
    ) -> Result<(AiApprovalAccessEvidence, bool), AiError> {
        let (preview, resources) = self
            .open_and_validate_evidence_payloads(record, scope, policy)
            .await?;
        let call = AiToolCallRecord::find_by_id(&self.database, &record.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Forbidden)?;
        let run = AiRunRecord::find_by_id(&self.database, &call.run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Forbidden)?;
        Self::assemble_access_evidence(record, preview, resources, &call, &run)
    }

    async fn open_and_validate_evidence_payloads(
        &self,
        record: &AiApprovalRecord,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
    ) -> Result<
        (
            AiCanonicalActionPreview,
            Vec<crate::AiApprovalResourceBinding>,
        ),
        AiError,
    > {
        let preview: AiCanonicalActionPreview = serde_json::from_value(
            self.open_value(
                policy,
                content_context(
                    "graphql_orm_ai_approvals",
                    record.id,
                    "protected_action_preview",
                    scope,
                ),
                record
                    .protected_action_preview
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?,
        )
        .map_err(|_| AiError::Forbidden)?;
        let resources: Vec<crate::AiApprovalResourceBinding> = serde_json::from_value(
            self.open_value(
                policy,
                content_context(
                    "graphql_orm_ai_approvals",
                    record.id,
                    "protected_resource_bindings",
                    scope,
                ),
                record
                    .protected_resource_bindings
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?,
        )
        .map_err(|_| AiError::Forbidden)?;
        crate::approvals::validate_preview_resources(
            &preview,
            &resources,
            &record.action_preview_hash,
        )
        .map_err(|_| AiError::Forbidden)?;
        let identities = [
            &record.binding_hash,
            &record.tool_fingerprint,
            &record.argument_hash,
            &record.principal_reference_fingerprint,
            &record.execution_target_id,
            &record.target_schema_fingerprint,
            &record.operation_name,
            &record.operation_document_hash,
            &record.result_projection_fingerprint,
            &record.disclosure_schema_fingerprint,
            &record.policy_version,
            &record.authorization_state_digest,
        ];
        if record.id.is_nil()
            || record.tool_call_id.is_nil()
            || identities.iter().any(|value| !valid_safe_reference(value))
        {
            return Err(AiError::Forbidden);
        }
        Ok((preview, resources))
    }

    fn assemble_access_evidence(
        record: &AiApprovalRecord,
        preview: AiCanonicalActionPreview,
        resources: Vec<crate::AiApprovalResourceBinding>,
        call: &AiToolCallRecord,
        run: &AiRunRecord,
    ) -> Result<(AiApprovalAccessEvidence, bool), AiError> {
        if run.session_id != record.session_id
            || call.approval_id != Some(record.id)
            || call.tool_fingerprint != record.tool_fingerprint
            || call.argument_hash != record.argument_hash
        {
            return Err(AiError::Forbidden);
        }
        let high_impact = call.risk == HIGH_IMPACT_RISK;
        Ok((
            AiApprovalAccessEvidence {
                approval_id: AiApprovalId(record.id),
                tool_call_id: crate::AiToolCallId(record.tool_call_id),
                binding_hash: record.binding_hash.clone(),
                tool_fingerprint: record.tool_fingerprint.clone(),
                argument_hash: record.argument_hash.clone(),
                principal_reference_fingerprint: record.principal_reference_fingerprint.clone(),
                execution_target_id: record.execution_target_id.clone(),
                target_schema_fingerprint: record.target_schema_fingerprint.clone(),
                operation_name: record.operation_name.clone(),
                operation_document_hash: record.operation_document_hash.clone(),
                result_projection_fingerprint: record.result_projection_fingerprint.clone(),
                disclosure_schema_fingerprint: record.disclosure_schema_fingerprint.clone(),
                policy_version: record.policy_version.clone(),
                authorization_state_digest: record.authorization_state_digest.clone(),
                resources,
                preview,
            },
            high_impact,
        ))
    }

    async fn visible_context(
        &self,
        principal: &AuthPrincipal,
        approval: &AiApprovalRecord,
        action: AiApprovalAction,
    ) -> Result<
        (
            AiScope,
            AiContentProtectionPolicy,
            AiApprovalAccessEvidence,
            bool,
        ),
        AiError,
    > {
        let session = AiSessionRecord::find_by_id(&self.database, &approval.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if session.state == "deleting" || session.deleted_at.is_some() {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !principal_tenant_permits(principal, &scope)
            || !self
                .access_policy
                .can_access_approval(principal, &scope, AiSessionId(session.id), action)
                .await
        {
            return Err(AiError::NotFound);
        }
        let policy = self.protection_policy(principal, &scope).await?;
        let (evidence, high_impact) = self
            .retained_access_evidence(approval, &scope, &policy)
            .await?;
        if !self
            .access_policy
            .can_access_bound_approval(
                principal,
                &scope,
                AiSessionId(session.id),
                action,
                &evidence,
            )
            .await
        {
            return Err(AiError::NotFound);
        }
        Ok((scope, policy, evidence, high_impact))
    }

    fn build_view(
        &self,
        record: &AiApprovalRecord,
        evidence: &AiApprovalAccessEvidence,
        high_impact: bool,
    ) -> Result<AiApprovalView, AiError> {
        let preview =
            serde_json::to_value(evidence.preview()).map_err(|_| AiError::PersistenceFailed)?;
        let state = if matches!(
            record.state.as_str(),
            "pending" | "approved" | "resume_claimed"
        ) && record.expires_at <= self.clock.now().unix_timestamp()
        {
            "expired".to_owned()
        } else {
            record.state.clone()
        };
        // Report the requirement a decision will actually enforce, including
        // for a HighImpact approval staged before step-up was forced.
        let recent_mfa_required = record.recent_mfa_required || high_impact;
        Ok(AiApprovalView {
            id: record.id,
            tool_call_id: record.tool_call_id,
            session_id: record.session_id,
            canonical_preview: async_graphql::Json(preview),
            state,
            recent_mfa_required,
            approver_subject: record.approver_subject.clone(),
            created_at: record.created_at,
            expires_at: record.expires_at,
            decided_at: record.decided_at,
            consumed_at: record.consumed_at,
            row_version: record.row_version,
        })
    }

    async fn view(
        &self,
        principal: &AuthPrincipal,
        record: &AiApprovalRecord,
    ) -> Result<AiApprovalView, AiError> {
        let (_, _, evidence, high_impact) = self
            .visible_context(principal, record, AiApprovalAction::Read)
            .await?;
        self.build_view(record, &evidence, high_impact)
    }

    #[allow(clippy::too_many_arguments)]
    async fn view_in_authorized_session(
        &self,
        principal: &AuthPrincipal,
        authorized_session_id: AiSessionId,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        record: &AiApprovalRecord,
        calls_by_id: &HashMap<Uuid, AiToolCallRecord>,
        runs_by_id: &HashMap<Uuid, AiRunRecord>,
    ) -> Result<AiApprovalView, AiError> {
        if record.session_id != authorized_session_id.0 {
            return Err(AiError::Forbidden);
        }
        let (preview, resources) = self
            .open_and_validate_evidence_payloads(record, scope, policy)
            .await?;
        let call = calls_by_id
            .get(&record.tool_call_id)
            .ok_or(AiError::Forbidden)?;
        let run = runs_by_id.get(&call.run_id).ok_or(AiError::Forbidden)?;
        let (evidence, high_impact) =
            Self::assemble_access_evidence(record, preview, resources, call, run)?;
        if !self
            .access_policy
            .can_access_bound_approval(
                principal,
                scope,
                AiSessionId(record.session_id),
                AiApprovalAction::Read,
                &evidence,
            )
            .await
        {
            return Err(AiError::NotFound);
        }
        self.build_view(record, &evidence, high_impact)
    }

    async fn transition_decision(
        &self,
        principal: &AuthPrincipal,
        id: Uuid,
        expected_version: i64,
        action: AiApprovalAction,
        expected_states: &'static [&'static str],
        next_state: &'static str,
    ) -> Result<AiApprovalView, AiError> {
        if expected_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid approval decision version".to_owned(),
            ));
        }
        let principal = self.current_request_principal(principal).await?;
        let current = AiApprovalRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let (scope, policy, _, _) = self.visible_context(&principal, &current, action).await?;
        let now = canonical_second(self.clock.now());
        // Visibility (including the tenant predicate) is settled above. A
        // decision that lost to the run's closure (cancellation, completion,
        // recovery) gets the stable refusal, not the version conflict the
        // closure's approval update would otherwise cause.
        let call = AiToolCallRecord::find_by_id(&self.database, &current.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        // HighImpact risk forces step-up whatever the approval row recorded,
        // so an approval staged without the flag cannot be decided without it.
        if current.recent_mfa_required || call.risk == HIGH_IMPACT_RISK {
            self.require_recent_mfa(&principal)?;
        }
        if call.approval_id == Some(current.id) {
            let run = AiRunRecord::find_by_id(&self.database, &call.run_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
            if run.session_id == current.session_id
                && run.state != crate::AiRunState::WaitingApproval.as_str()
            {
                return Err(AiError::InvalidInput(
                    crate::AI_APPROVAL_RUN_NOT_WAITING.to_owned(),
                ));
            }
        }
        if current.row_version != expected_version
            || !expected_states.contains(&current.state.as_str())
            || current.expires_at <= now.unix_timestamp()
        {
            return Err(AiError::Conflict);
        }
        let event_id = Uuid::new_v4();
        let actor_subject = principal.subject().to_owned();
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                serde_json::json!({
                    "approvalId": id,
                    "state": next_state,
                    "actorSubject": actor_subject
                }),
            )
            .await?;
        let record_decision = expected_states.contains(&"pending");
        let event_type = if next_state == "revoked" {
            "approval_revoked"
        } else {
            "approval_decided"
        };
        let updated = retry_transaction(crate::orm_runs::DEFAULT_TRANSACTION_RETRIES, || {
            let actor_subject = actor_subject.clone();
            let protected_event = protected_event.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = tx
                            .find_by_id::<AiApprovalRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        // An approval is decided for one waiting run. Once the
                        // run has left its wait no decision can take effect, so
                        // every decision is refused with a stable code rather
                        // than committing a change nothing will act on.
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&current.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&call.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if call.approval_id != Some(current.id)
                            || run.session_id != current.session_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if run.state != crate::AiRunState::WaitingApproval.as_str() {
                            return Err(OrmPublicError::with_message(
                                OrmErrorCode::InvalidInput,
                                crate::AI_APPROVAL_RUN_NOT_WAITING,
                            ));
                        }
                        // Checked after the run state, so a closure that wins
                        // a serialization race against this decision is still
                        // reported with the stable refusal on retry.
                        if current.row_version != expected_version
                            || !expected_states.contains(&current.state.as_str())
                            || current.expires_at <= now.unix_timestamp()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&current.session_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let session_update = tx
                            .compare_and_swap::<AiSessionRecord>(
                                &session.id,
                                session.row_version,
                                AiSessionRecordWhereInput::default(),
                                UpdateAiSessionRecordInput {
                                    stream_head: Some(event_sequence),
                                    last_activity_at: Some(now.unix_timestamp()),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let approval_update = tx
                            .compare_and_swap::<AiApprovalRecord>(
                                &current.id,
                                current.row_version,
                                AiApprovalRecordWhereInput::default(),
                                UpdateAiApprovalRecordInput {
                                    state: Some(next_state.to_owned()),
                                    approver_subject: record_decision
                                        .then_some(Some(actor_subject.clone())),
                                    decided_at: record_decision
                                        .then_some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let updated = match approval_update {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: event_id,
                            session_id: session.id,
                            sequence: event_sequence,
                            event_type: event_type.to_owned(),
                            run_id: None,
                            causation_id: Some(id.to_string()),
                            correlation_id: id.to_string(),
                            protected_payload: protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                        Ok(updated)
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        self.view(&principal, &updated).await
    }
}

#[async_trait]
impl AiApprovalService for OrmAiApprovalService {
    async fn approvals(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiApprovalConnection, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if session.state == "deleting" || session.deleted_at.is_some() {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !principal_tenant_permits(&principal, &scope)
            || !self
                .access_policy
                .can_access_approval(&principal, &scope, session_id, AiApprovalAction::Read)
                .await
        {
            return Err(AiError::NotFound);
        }
        let connection = {
            let filter = AiApprovalRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id.0),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                page_input(&page, false),
                move |chunk| {
                    AiApprovalRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
                },
            )
        }
        .await
        .map_err(map_orm)?;
        let mut edges = Vec::with_capacity(connection.edges.len());
        if !connection.edges.is_empty() {
            let policy = self.protection_policy(&principal, &scope).await?;
            let call_ids = connection
                .edges
                .iter()
                .map(|edge| edge.node.tool_call_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>();
            let (calls_by_id, runs_by_id) = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        let mut calls_by_id = HashMap::with_capacity(call_ids.len());
                        for chunk in call_ids.chunks(APPROVAL_BATCH_LOOKUP_SIZE) {
                            let limit = i64::try_from(chunk.len())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let rows = tx
                                .query::<AiToolCallRecord>()
                                .filter(AiToolCallRecordWhereInput {
                                    id: Some(UuidFilter {
                                        in_list: Some(chunk.to_vec()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(limit)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            for call in rows {
                                calls_by_id.insert(call.id, call);
                            }
                        }
                        let run_ids = calls_by_id
                            .values()
                            .map(|call| call.run_id)
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect::<Vec<_>>();
                        let mut runs_by_id = HashMap::with_capacity(run_ids.len());
                        for chunk in run_ids.chunks(APPROVAL_BATCH_LOOKUP_SIZE) {
                            let limit = i64::try_from(chunk.len())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let rows = tx
                                .query::<AiRunRecord>()
                                .filter(AiRunRecordWhereInput {
                                    id: Some(UuidFilter {
                                        in_list: Some(chunk.to_vec()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(limit)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            for run in rows {
                                runs_by_id.insert(run.id, run);
                            }
                        }
                        Ok((calls_by_id, runs_by_id))
                    })
                })
                .await
                .map_err(map_transaction)?;
            for edge in connection.edges {
                if edge.node.session_id != session_id.0 {
                    continue;
                }
                match self
                    .view_in_authorized_session(
                        &principal,
                        session_id,
                        &scope,
                        &policy,
                        &edge.node,
                        &calls_by_id,
                        &runs_by_id,
                    )
                    .await
                {
                    Ok(node) => edges.push(AiApprovalEdge {
                        node,
                        cursor: edge.cursor,
                    }),
                    Err(AiError::NotFound | AiError::Forbidden) => continue,
                    Err(error) => return Err(error),
                }
            }
        }
        let mut page_info = connection.page_info;
        page_info.total_count = None;
        Ok(AiApprovalConnection { edges, page_info })
    }

    async fn approval(
        &self,
        principal: &AuthPrincipal,
        approval_id: AiApprovalId,
    ) -> Result<Option<AiApprovalView>, AiError> {
        let principal = self.current_request_principal(principal).await?;
        let Some(record) = AiApprovalRecord::find_by_id(&self.database, &approval_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        match self.view(&principal, &record).await {
            Ok(view) => Ok(Some(view)),
            Err(AiError::NotFound | AiError::Forbidden) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn decide_approval(
        &self,
        principal: &AuthPrincipal,
        input: DecideAiApprovalInput,
    ) -> Result<AiApprovalView, AiError> {
        let next_state = match input.decision {
            AiApprovalDecision::Approve => "approved",
            AiApprovalDecision::Deny => "denied",
        };
        self.transition_decision(
            principal,
            input.id,
            input.expected_version,
            AiApprovalAction::Decide,
            &["pending"],
            next_state,
        )
        .await
    }

    async fn revoke_approval(
        &self,
        principal: &AuthPrincipal,
        input: RevokeAiApprovalInput,
    ) -> Result<AiApprovalView, AiError> {
        self.transition_decision(
            principal,
            input.id,
            input.expected_version,
            AiApprovalAction::Revoke,
            &["approved", "resume_claimed"],
            "revoked",
        )
        .await
    }
}

/// ORM-backed bounded reconciler for live runs parked on approval.
///
/// The worker rehydrates the current principal and current deployment wait
/// policy before retaining a pending or approved wait. It can only leave the
/// wait parked, cancel it, or close malformed linkage as `RecoveryRequired`.
/// It never claims, consumes, resumes, or executes an approval.
#[derive(Clone)]
pub struct OrmAiApprovalWaitReconciliationService {
    database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    run_service: OrmAiRunService,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    wait_policy: Arc<dyn AiApprovalWaitReconciliationPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    clock: Arc<dyn Clock>,
    limits: AiApprovalWaitReconciliationLimits,
    scan_cursor: Arc<std::sync::Mutex<Option<String>>>,
}

impl OrmAiApprovalWaitReconciliationService {
    /// Creates a fail-closed live approval-wait reconciler.
    pub fn new(
        database: Database<AiOrmBackend>,
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        wait_policy: Arc<dyn AiApprovalWaitReconciliationPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            wait_policy,
            protection_policy,
            content_protector,
            clock,
            limits: AiApprovalWaitReconciliationLimits::default(),
            scan_cursor: Arc::default(),
        }
    }

    /// Overrides deployment-owned hard limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiApprovalWaitReconciliationLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the ORM database handle for host schema wiring.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// Reconciles one bounded window of live `WaitingApproval` runs.
    ///
    /// Run this pass before generic expired-lease recovery. Restored waits are
    /// deliberately excluded because restore reconciliation already closes
    /// them as `RecoveryRequired`.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid input, a failed candidate scan, or a
    /// failed durable progress stamp (after processing the other candidates).
    /// Candidate authority, protection, policy and state failures are counted
    /// as skipped; individual CAS races are counted separately.
    pub async fn reconcile_waits(
        &self,
        worker_id: &str,
    ) -> Result<AiApprovalWaitReconciliationReport, AiError> {
        validate_worker_id(worker_id)?;
        let now = canonical_second(self.clock.now());
        let candidates = self.load_candidates().await?;
        let mut report = AiApprovalWaitReconciliationReport::default();
        let mut stamp_error = None;
        for run in candidates {
            let id = run.id;
            let version = run.row_version;
            let state = run.state.clone();
            let active_lease = run.lease_owner.is_some()
                && run
                    .lease_expires_at
                    .is_some_and(|expiry| expiry > now.unix_timestamp());
            let result: Result<(), AiError> = async {
                let snapshot = self.load_snapshot(run).await?;
                let session = snapshot
                    .session
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?;
                let reference: PrincipalReference =
                    serde_json::from_value(snapshot.run.principal_reference.clone())
                        .map_err(|_| AiError::PersistenceFailed)?;
                // A legacy run whose stored reference is delegated or sessionless
                // is closed without resolving it: resolution would yield the user
                // session behind it. No host policy, protection or wait-policy
                // callback runs for it.
                let resolved = if crate::principal_projection::is_delegated_reference(&reference) {
                    None
                } else {
                    Some(self.resolve_current(&reference).await?)
                };
                let (owner_kind, owner_subject) = match resolved.as_ref() {
                    Some(resolved) => principal_identity(resolved.principal()),
                    None => ("user".to_owned(), reference.subject.as_str()),
                };
                if session.id != snapshot.run.session_id
                    || session.owner_principal_kind != owner_kind
                    || session.owner_subject != owner_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                let scope = record_scope(session);
                let protection = match resolved.as_ref() {
                    Some(resolved) => Some(
                        self.current_protection_policy(resolved.principal(), &scope)
                            .await?,
                    ),
                    None => None,
                };
                let linkage_valid = approval_wait_linkage_is_valid(&snapshot, &reference);
                let approval_state = snapshot
                    .approval
                    .as_ref()
                    .and_then(|approval| parse_state(&approval.state).ok());

                let (outcome, outcome_code, policy_version, report_kind) = if let Some(resolved) =
                    resolved.as_ref()
                {
                    if !linkage_valid || approval_state.is_none() {
                        (
                            PreparedApprovalWaitOutcome::RecoveryRequired {
                                approval_id: snapshot.approval.as_ref().map(|approval| approval.id),
                                tool_call_id: snapshot.call.as_ref().map(|call| call.id),
                            },
                            "approval_wait_linkage_invalid",
                            None,
                            ApprovalWaitReportKind::RecoveryRequired,
                        )
                    } else {
                        let approval = snapshot
                            .approval
                            .as_ref()
                            .expect("valid approval linkage has an approval");
                        let state = approval_state.unwrap_or(AiApprovalState::Consumed);
                        let (reason, call_state, next_approval_state, policy_version, report_kind) =
                            match state {
                                AiApprovalState::Denied => (
                                    "approval_denied",
                                    "approval_denied",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::Denied,
                                ),
                                AiApprovalState::Revoked => (
                                    "approval_revoked",
                                    "approval_revoked",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::Revoked,
                                ),
                                AiApprovalState::Expired => (
                                    "approval_expired",
                                    "approval_expired",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::Expired,
                                ),
                                AiApprovalState::Pending | AiApprovalState::Approved
                                    if session.state != "active"
                                        || session.deleted_at.is_some() =>
                                {
                                    (
                                        "approval_wait_session_unavailable",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        None,
                                        ApprovalWaitReportKind::Expired,
                                    )
                                }
                                AiApprovalState::Pending | AiApprovalState::Approved
                                    if approval.expires_at <= now.unix_timestamp() =>
                                {
                                    (
                                        "approval_expired",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        None,
                                        ApprovalWaitReportKind::Expired,
                                    )
                                }
                                AiApprovalState::Pending | AiApprovalState::Approved
                                    if approval_wait_cutoff_reached(
                                        approval.created_at,
                                        now,
                                        self.limits.maximum_pending_duration,
                                    ) =>
                                {
                                    (
                                        "approval_wait_cutoff",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        None,
                                        ApprovalWaitReportKind::Expired,
                                    )
                                }
                                AiApprovalState::Pending | AiApprovalState::Approved => {
                                    let context = AiApprovalWaitPolicyContext {
                                        scope: scope.clone(),
                                        session_id: AiSessionId(session.id),
                                        run_id: AiRunId(snapshot.run.id),
                                        approval_id: AiApprovalId(approval.id),
                                        approval_state: state,
                                    };
                                    let decision = self
                                        .wait_policy
                                        .evaluate_wait(resolved.principal(), &context)
                                        .await?;
                                    if decision.may_continue() {
                                        report.still_waiting += 1;
                                        return Ok(());
                                    }
                                    (
                                        "approval_wait_policy_cancelled",
                                        "approval_expired",
                                        Some("expired".to_owned()),
                                        Some(decision.policy_version().to_owned()),
                                        ApprovalWaitReportKind::Policy,
                                    )
                                }
                                AiApprovalState::ResumeClaimed | AiApprovalState::Consumed => (
                                    "approval_wait_linkage_invalid",
                                    "approval_expired",
                                    None,
                                    None,
                                    ApprovalWaitReportKind::RecoveryRequired,
                                ),
                            };
                        if report_kind == ApprovalWaitReportKind::RecoveryRequired {
                            (
                                PreparedApprovalWaitOutcome::RecoveryRequired {
                                    approval_id: Some(approval.id),
                                    tool_call_id: snapshot.call.as_ref().map(|call| call.id),
                                },
                                reason,
                                policy_version,
                                report_kind,
                            )
                        } else {
                            (
                                PreparedApprovalWaitOutcome::Cancelled(Box::new(
                                    wait_cancellation(&snapshot, next_approval_state, call_state),
                                )),
                                reason,
                                policy_version,
                                report_kind,
                            )
                        }
                    }
                } else {
                    delegated_wait_outcome(&snapshot, linkage_valid, approval_state)
                };

                let event_id = Uuid::new_v4();
                let protected_event = match protection.as_ref() {
                Some(protection) => Some(
                    self.protect_event(
                        protection,
                        event_id,
                        &scope,
                        serde_json::json!({
                            "runId": snapshot.run.id,
                            "approvalId": snapshot.approval.as_ref().map(|approval| approval.id),
                            "toolCallId": snapshot.call.as_ref().map(|call| call.id),
                            "outcomeCode": outcome_code
                        }),
                    )
                    .await?,
                ),
                None => None,
            };
                let prepared = PreparedApprovalWaitReconciliation {
                    expected_run: snapshot.run,
                    expected_owner_principal_kind: owner_kind,
                    expected_owner_subject: owner_subject.to_owned(),
                    expected_scope_kind: scope.kind,
                    expected_scope_id: scope.id,
                    expected_tenant_id: scope.tenant_id,
                    outcome,
                    outcome_code: outcome_code.to_owned(),
                    policy_version,
                    event_id,
                    protected_event,
                    worker_id: worker_id.to_owned(),
                };
                match self.run_service.reconcile_approval_wait(prepared).await {
                    Ok(()) => report.record(report_kind),
                    Err(AiError::Conflict) => report.raced += 1,
                    Err(error) => return Err(error),
                }
                Ok(())
            }
            .await;
            if result.is_ok() {
                continue;
            }
            report.skipped += 1;
            // Live workers retain their original CAS fence, even on resolution failure.
            if active_lease {
                continue;
            }
            let stamp = retry_transaction(self.run_service.maximum_transaction_retries(), || {
                let state = state.clone();
                self.database
                    .transaction(TransactionMode::StateMachine, move |tx| {
                        Box::pin(async move {
                            crate::orm_runs::stamp_run_recovery_progress(
                                tx,
                                id,
                                version,
                                &state,
                                now.unix_timestamp(),
                            )
                            .await
                        })
                    })
            })
            .await;
            if let Err(error) = stamp {
                stamp_error.get_or_insert_with(|| map_transaction(error));
            }
        }
        if let Some(error) = stamp_error {
            return Err(error);
        }
        Ok(report)
    }

    async fn load_candidates(&self) -> Result<Vec<AiRunRecord>, AiError> {
        let after = self
            .scan_cursor
            .lock()
            .map_err(|_| AiError::PersistenceFailed)?
            .clone();
        // Deployment-validated internal bounds must not inherit a client page
        // ceiling. Only this read's cloned handle changes; the host keeps its cap.
        let database = self.database.clone().with_pagination_config(
            graphql_orm::graphql::orm::PaginationConfig::explicit_only(
                self.limits.maximum_candidate_scan as i64,
            ),
        );
        let page = AiRunRecord::keyset_connection_page(
            &database,
            AiRunRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(crate::AiRunState::WaitingApproval.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            KeysetConnectionInput {
                after,
                first: Some(self.limits.maximum_candidate_scan as i64),
                ..Default::default()
            },
        )
        .await
        .map_err(map_orm)?;
        // Paging is read-only: valid waits and live lease fences must never be stamped.
        *self
            .scan_cursor
            .lock()
            .map_err(|_| AiError::PersistenceFailed)? = if page.page_info.has_next_page {
            page.page_info.end_cursor
        } else {
            None
        };
        Ok(page.edges.into_iter().map(|edge| edge.node).collect())
    }

    async fn load_snapshot(&self, run: AiRunRecord) -> Result<ApprovalWaitSnapshot, AiError> {
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&run.session_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let calls = tx
                        .query::<AiToolCallRecord>()
                        .filter(AiToolCallRecordWhereInput {
                            run_id: Some(UuidFilter {
                                eq: Some(run.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(4_097)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let waiting_calls = calls
                        .iter()
                        .filter(|call| {
                            call.lease_generation == run.lease_generation
                                && call.state == ToolCallState::WaitingApproval.as_str()
                        })
                        .collect::<Vec<_>>();
                    let call = (waiting_calls.len() == 1).then(|| waiting_calls[0].clone());
                    let native_candidate = match call.as_ref() {
                        Some(call) => tx
                            .find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let step = match call.as_ref() {
                        Some(call) => tx
                            .find_by_id::<AiRunStepRecord>(&call.id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let approval = match call.as_ref().and_then(|call| call.approval_id) {
                        Some(approval_id) => tx
                            .find_by_id::<AiApprovalRecord>(&approval_id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let latest_checkpoint = match run.latest_checkpoint_id {
                        Some(checkpoint_id) => tx
                            .query::<AiRunCheckpointRecord>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(checkpoint_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let (checkpoint, parked_checkpoint, attempt_outcome) = match latest_checkpoint {
                        Some(latest) if latest.checkpoint_kind == "approval_wait_parked" => {
                            let candidates = tx
                                .query::<AiRunCheckpointRecord>()
                                .filter(AiRunCheckpointRecordWhereInput {
                                    run_id: Some(UuidFilter {
                                        eq: Some(run.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(4_097)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            let bounded_sources = candidates.len() < 4_097;
                            let source = candidates
                                .into_iter()
                                .filter(|candidate| {
                                    bounded_sources
                                        && match native_candidate.as_ref() {
                                            Some(native) => candidate.checkpoint_kind
                                                == crate::orm_runs::native_checkpoints::SOURCE_KIND
                                                && native.settled_checkpoint_id
                                                    == Some(candidate.id),
                                            None => {
                                                candidate.checkpoint_kind
                                                    == "provider_turn_persisted"
                                            }
                                        }
                                        && candidate.attempt_id == latest.attempt_id
                                        && candidate.lease_generation == latest.lease_generation
                                        && candidate.provider_response_id
                                            == latest.provider_response_id
                                        && candidate.budget_reservation_id
                                            == latest.budget_reservation_id
                                })
                                .collect::<Vec<_>>();
                            let source = (source.len() == 1).then(|| source[0].clone());
                            let outcome = tx
                                .query::<AiRunAttemptOutcomeRecord>()
                                .filter(AiRunAttemptOutcomeRecordWhereInput {
                                    attempt_id: Some(UuidFilter {
                                        eq: Some(latest.attempt_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_one()
                                .await
                                .map_err(OrmPublicError::from)?;
                            (source, Some(latest), outcome)
                        }
                        Some(latest) => (Some(latest), None, None),
                        None => (None, None, None),
                    };
                    let reservation = match checkpoint
                        .as_ref()
                        .and_then(|checkpoint| checkpoint.budget_reservation_id)
                    {
                        Some(reservation_id) => tx
                            .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let native_linkage_valid =
                        match (&native_candidate, &checkpoint, &reservation, &approval) {
                            (
                                Some(candidate),
                                Some(checkpoint),
                                Some(reservation),
                                Some(approval),
                            ) => {
                                match crate::orm_runs::native_checkpoints::waiting(
                                    tx,
                                    candidate,
                                    checkpoint,
                                    reservation,
                                    approval,
                                )
                                .await
                                .map_err(OrmPublicError::from)
                                {
                                    Ok(()) => true,
                                    Err(error)
                                        if matches!(
                                            error.code,
                                            OrmErrorCode::Conflict | OrmErrorCode::NotFound
                                        ) =>
                                    {
                                        false
                                    }
                                    Err(error) => return Err(error),
                                }
                            }
                            _ => false,
                        };
                    Ok(ApprovalWaitSnapshot {
                        run,
                        session,
                        calls,
                        call,
                        step,
                        approval,
                        checkpoint,
                        parked_checkpoint,
                        attempt_outcome,
                        reservation,
                        native_candidate,
                        native_linkage_valid,
                    })
                })
            })
            .await
            .map_err(map_transaction)
    }

    async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let resolved = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let checked_at = self.clock.now();
        if resolved.resolved_at() > checked_at
            || checked_at - resolved.resolved_at() > self.limits.maximum_principal_age
            || resolved.reference() != reference
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(resolved)
    }

    async fn current_protection_policy(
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

    async fn protect_event(
        &self,
        policy: &AiContentProtectionPolicy,
        event_id: Uuid,
        scope: &AiScope,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(
                policy,
                &content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    scope,
                ),
                value,
            )
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}

struct ApprovalWaitSnapshot {
    run: AiRunRecord,
    session: Option<AiSessionRecord>,
    calls: Vec<AiToolCallRecord>,
    call: Option<AiToolCallRecord>,
    step: Option<AiRunStepRecord>,
    approval: Option<AiApprovalRecord>,
    checkpoint: Option<AiRunCheckpointRecord>,
    parked_checkpoint: Option<AiRunCheckpointRecord>,
    attempt_outcome: Option<AiRunAttemptOutcomeRecord>,
    reservation: Option<AiBudgetReservationRecord>,
    native_candidate: Option<AiNativeApprovalCandidateRecord>,
    native_linkage_valid: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApprovalWaitReportKind {
    Denied,
    Revoked,
    Expired,
    Policy,
    Delegated,
    RecoveryRequired,
}

impl AiApprovalWaitReconciliationReport {
    fn record(&mut self, kind: ApprovalWaitReportKind) {
        match kind {
            ApprovalWaitReportKind::Denied => self.cancelled_denied += 1,
            ApprovalWaitReportKind::Revoked => self.cancelled_revoked += 1,
            ApprovalWaitReportKind::Expired => self.cancelled_expired += 1,
            ApprovalWaitReportKind::Policy => self.cancelled_policy += 1,
            ApprovalWaitReportKind::Delegated => self.cancelled_delegated += 1,
            ApprovalWaitReportKind::RecoveryRequired => self.recovery_required += 1,
        }
    }
}

fn wait_cancellation(
    snapshot: &ApprovalWaitSnapshot,
    next_approval_state: Option<String>,
    call_state: &str,
) -> PreparedApprovalWaitCancellation {
    PreparedApprovalWaitCancellation {
        call: snapshot
            .call
            .clone()
            .expect("valid approval linkage has a tool call"),
        step: snapshot
            .step
            .clone()
            .expect("valid approval linkage has a run step"),
        approval: snapshot
            .approval
            .clone()
            .expect("valid approval linkage has an approval"),
        checkpoint: snapshot
            .checkpoint
            .clone()
            .expect("valid approval linkage has a checkpoint"),
        parked_checkpoint: snapshot.parked_checkpoint.clone(),
        attempt_outcome: snapshot.attempt_outcome.clone(),
        next_approval_state,
        call_state: call_state.to_owned(),
    }
}

/// Closes a wait whose stored principal reference is delegated or sessionless
/// with [`crate::principal_projection::DELEGATED_REFERENCE_CODE`]. A live
/// approval is expired so it can never be consumed; a malformed or already
/// claimed graph is closed for operator recovery as usual.
fn delegated_wait_outcome(
    snapshot: &ApprovalWaitSnapshot,
    linkage_valid: bool,
    approval_state: Option<AiApprovalState>,
) -> (
    PreparedApprovalWaitOutcome,
    &'static str,
    Option<String>,
    ApprovalWaitReportKind,
) {
    let code = crate::principal_projection::DELEGATED_REFERENCE_CODE;
    let (call_state, next_approval_state) = match approval_state {
        Some(AiApprovalState::Denied) if linkage_valid => ("approval_denied", None),
        Some(AiApprovalState::Revoked) if linkage_valid => ("approval_revoked", None),
        Some(AiApprovalState::Expired) if linkage_valid => ("approval_expired", None),
        Some(AiApprovalState::Pending | AiApprovalState::Approved) if linkage_valid => {
            ("approval_expired", Some("expired".to_owned()))
        }
        _ => {
            return (
                PreparedApprovalWaitOutcome::RecoveryRequired {
                    approval_id: snapshot.approval.as_ref().map(|approval| approval.id),
                    tool_call_id: snapshot.call.as_ref().map(|call| call.id),
                },
                code,
                None,
                ApprovalWaitReportKind::RecoveryRequired,
            );
        }
    };
    (
        PreparedApprovalWaitOutcome::Cancelled(Box::new(wait_cancellation(
            snapshot,
            next_approval_state,
            call_state,
        ))),
        code,
        None,
        ApprovalWaitReportKind::Delegated,
    )
}

fn approval_wait_linkage_is_valid(
    snapshot: &ApprovalWaitSnapshot,
    principal_reference: &PrincipalReference,
) -> bool {
    let (
        Some(session),
        Some(call),
        Some(step),
        Some(approval),
        Some(checkpoint),
        Some(reservation),
    ) = (
        snapshot.session.as_ref(),
        snapshot.call.as_ref(),
        snapshot.step.as_ref(),
        snapshot.approval.as_ref(),
        snapshot.checkpoint.as_ref(),
        snapshot.reservation.as_ref(),
    )
    else {
        return false;
    };
    let parked_checkpoint = snapshot.parked_checkpoint.as_ref();
    let attempt_id = match (snapshot.run.attempt_id, parked_checkpoint) {
        (Some(attempt_id), None) => attempt_id,
        (None, Some(checkpoint)) => checkpoint.attempt_id,
        _ => return false,
    };
    let Some(provider_response_id) = checkpoint
        .provider_response_id
        .as_deref()
        .filter(|value| valid_safe_reference(value))
    else {
        return false;
    };
    let Some(budget_reservation_id) = checkpoint.budget_reservation_id else {
        return false;
    };
    let Some(protected_state) = checkpoint.protected_state.as_ref().filter(|state| {
        serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
    }) else {
        return false;
    };
    let expected_hash = coordinator_checkpoint_hash(
        AiRunId(snapshot.run.id),
        attempt_id,
        snapshot.run.lease_generation,
        checkpoint.id,
        &checkpoint.checkpoint_kind,
        &reservation.provider_kind,
        &reservation.provider_model,
        Some(provider_response_id),
        budget_reservation_id,
        protected_state,
    );
    let parked_graph_valid = match parked_checkpoint {
        Some(parked) => {
            let Some(parked_state) = parked.protected_state.as_ref().filter(|state| {
                serde_json::to_vec(state).is_ok_and(|encoded| encoded.len() <= 64 * 1024 * 1024)
            }) else {
                return false;
            };
            let parked_hash = coordinator_checkpoint_hash(
                AiRunId(snapshot.run.id),
                attempt_id,
                snapshot.run.lease_generation,
                parked.id,
                &parked.checkpoint_kind,
                &reservation.provider_kind,
                &reservation.provider_model,
                Some(provider_response_id),
                budget_reservation_id,
                parked_state,
            );
            let Some(outcome) = snapshot.attempt_outcome.as_ref() else {
                return false;
            };
            snapshot.run.attempt_id.is_none()
                && snapshot.run.lease_owner.is_none()
                && snapshot.run.lease_expires_at.is_none()
                && snapshot.run.lease_heartbeat_at.is_none()
                && snapshot.run.error_code.as_deref() == Some("approval_wait_parked")
                && snapshot.run.latest_checkpoint_id == Some(parked.id)
                && parked.run_id == snapshot.run.id
                && parked.attempt_id == attempt_id
                && parked.lease_generation == snapshot.run.lease_generation
                && parked.checkpoint_kind == "approval_wait_parked"
                && parked.provider_response_id.as_deref() == Some(provider_response_id)
                && parked.budget_reservation_id == Some(budget_reservation_id)
                && parked.assistant_message_id.is_none()
                && parked_hash.is_ok_and(|expected| parked.checkpoint_hash == expected)
                && outcome.run_id == snapshot.run.id
                && outcome.attempt_id == attempt_id
                && outcome.lease_generation == snapshot.run.lease_generation
                && outcome.final_state == crate::AiRunState::WaitingApproval.as_str()
                && outcome.outcome_code == "approval_wait_parked"
                && outcome.provider_response_id.as_deref() == Some(provider_response_id)
        }
        None => {
            snapshot.run.attempt_id == Some(attempt_id)
                && snapshot
                    .run
                    .lease_owner
                    .as_deref()
                    .is_some_and(|worker| validate_worker_id(worker).is_ok())
                && snapshot.run.lease_expires_at.is_some()
                && snapshot.run.lease_heartbeat_at.is_some()
                && snapshot.run.error_code.is_none()
                && snapshot.run.latest_checkpoint_id == Some(checkpoint.id)
                && snapshot.attempt_outcome.is_none()
        }
    };
    let native_source =
        checkpoint.checkpoint_kind == crate::orm_runs::native_checkpoints::SOURCE_KIND;
    if native_source {
        if !snapshot.native_linkage_valid || parked_checkpoint.is_none() {
            return false;
        }
    } else if snapshot.native_candidate.is_some() {
        return false;
    }
    let relevant_calls = snapshot
        .calls
        .iter()
        .filter(|candidate| {
            candidate.lease_generation == snapshot.run.lease_generation
                && candidate.provider_response_id.as_deref() == Some(provider_response_id)
                && candidate.budget_reservation_id == Some(budget_reservation_id)
        })
        .collect::<Vec<_>>();
    snapshot.calls.len() < 4_097
        && snapshot.run.state == crate::AiRunState::WaitingApproval.as_str()
        && snapshot.run.lease_generation > 0
        && parked_graph_valid
        && checkpoint.run_id == snapshot.run.id
        && checkpoint.attempt_id == attempt_id
        && checkpoint.lease_generation == snapshot.run.lease_generation
        && (native_source || checkpoint.checkpoint_kind == "provider_turn_persisted")
        && checkpoint.assistant_message_id.is_none()
        && expected_hash.is_ok_and(|expected_hash| checkpoint.checkpoint_hash == expected_hash)
        && reservation.id == budget_reservation_id
        && reservation.scope_kind == session.scope_kind
        && reservation.scope_id == session.scope_id
        && reservation.tenant_id == session.tenant_id
        && reservation.principal_kind == session.owner_principal_kind
        && reservation.principal_subject == session.owner_subject
        && reservation.session_id == session.id
        && reservation.run_id == snapshot.run.id
        && reservation.attempt_id == attempt_id
        && reservation.lease_generation == snapshot.run.lease_generation
        && reservation.state == "committed"
        && reservation.actual_runs == Some(1)
        && reservation.reconciled_at.is_some()
        && (native_source || (relevant_calls.len() == 1 && relevant_calls[0].id == call.id))
        && call.run_id == snapshot.run.id
        && call.lease_generation == snapshot.run.lease_generation
        && call.provider_kind.as_deref() == Some(reservation.provider_kind.as_str())
        && call.provider_model.as_deref() == Some(reservation.provider_model.as_str())
        && call.provider_response_id.as_deref() == Some(provider_response_id)
        && call.budget_reservation_id == Some(budget_reservation_id)
        && (native_source || call.tool_call_index == 0)
        && call.state == ToolCallState::WaitingApproval.as_str()
        && call.completed_at.is_none()
        && call.protected_result.is_none()
        && call.approval_id == Some(approval.id)
        && call.risk != "read_only"
        && step.id == call.id
        && step.run_id == snapshot.run.id
        && step.lease_generation == snapshot.run.lease_generation
        && step.step_kind == "application_tool"
        && step.state == "running"
        && step.finished_at.is_none()
        && approval.tool_call_id == call.id
        && approval.session_id == session.id
        && approval.principal_subject == principal_reference.subject
        && approval.principal_reference_fingerprint
            == AiApprovalBinding::principal_fingerprint(principal_reference)
        && approval.argument_hash == call.argument_hash
        && approval.tool_fingerprint == call.tool_fingerprint
        && approval.maximum_uses == 1
        && approval.consumed_uses == 0
        && approval.consumed_at.is_none()
}

fn approval_wait_cutoff_reached(
    created_at: i64,
    now: OffsetDateTime,
    maximum_pending_duration: Duration,
) -> bool {
    created_at
        .checked_add(maximum_pending_duration.whole_seconds())
        .is_none_or(|cutoff| cutoff <= now.unix_timestamp())
}

fn valid_safe_reference(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1_024 && !value.chars().any(char::is_control)
}

fn record_matches_binding(
    record: &AiApprovalRecord,
    binding: &AiApprovalBinding,
    preview: &AiCanonicalActionPreview,
) -> bool {
    record.tool_call_id == binding.tool_call_id.0
        && record.session_id == binding.session_id.0
        && record.principal_reference_fingerprint == binding.principal_reference_fingerprint
        && record.delegated_actor_subject == binding.delegated_actor_subject
        && record.delegation_reference == binding.delegation_reference
        && record.argument_hash == binding.argument_hash
        && record.tool_fingerprint == binding.tool_fingerprint
        && record.binding_hash == binding.stable_hash()
        && record.execution_target_id == binding.operation.target_id.as_str()
        && record.target_schema_fingerprint == binding.operation.schema_fingerprint
        && record.operation_name == binding.operation.operation_name
        && record.operation_document_hash == binding.operation.document_hash
        && record.result_projection_fingerprint == binding.operation.result_projection_fingerprint
        && record.disclosure_schema_fingerprint == binding.operation.disclosure_schema_fingerprint
        && record.policy_version == binding.policy_version
        && record.authorization_state_digest == binding.authorization_state_digest
        && record.action_preview_hash == preview.stable_hash()
        && record.action_preview_hash == binding.preview_hash
}

fn canonical_resources(
    resources: &[crate::AiApprovalResourceBinding],
) -> Vec<crate::AiApprovalResourceBinding> {
    let mut resources = resources.to_vec();
    resources.sort();
    resources
}

fn canonical_preview(preview: &AiCanonicalActionPreview) -> AiCanonicalActionPreview {
    let mut preview = preview.clone();
    preview.targets.sort();
    preview
}

fn validate_binding_fields(binding: &AiApprovalBinding) -> Result<(), AiError> {
    let values = [
        binding.tool_fingerprint.as_str(),
        binding.argument_hash.as_str(),
        binding.operation.schema_fingerprint.as_str(),
        binding.operation.operation_name.as_str(),
        binding.operation.document_hash.as_str(),
        binding.operation.result_projection_fingerprint.as_str(),
        binding.operation.disclosure_schema_fingerprint.as_str(),
        binding.principal_reference_fingerprint.as_str(),
        binding.policy_version.as_str(),
        binding.authorization_state_digest.as_str(),
        binding.preview_hash.as_str(),
    ];
    if values
        .iter()
        .any(|value| value.is_empty() || value.len() > 1_024 || value.chars().any(char::is_control))
        || binding
            .delegation_reference
            .as_ref()
            .is_some_and(|value| value.is_empty() || value.len() > 1_024)
        || binding
            .delegated_actor_subject
            .as_ref()
            .is_some_and(|value| value.is_empty() || value.len() > 512)
        || !binding.operation.generated_operation_shape_is_valid()
    {
        return Err(AiError::InvalidConfiguration(
            "approval binding contains invalid fields".to_owned(),
        ));
    }
    Ok(())
}

fn parse_state(state: &str) -> Result<AiApprovalState, AiError> {
    match state {
        "pending" => Ok(AiApprovalState::Pending),
        "approved" => Ok(AiApprovalState::Approved),
        "resume_claimed" => Ok(AiApprovalState::ResumeClaimed),
        "denied" => Ok(AiApprovalState::Denied),
        "expired" => Ok(AiApprovalState::Expired),
        "revoked" => Ok(AiApprovalState::Revoked),
        "consumed" => Ok(AiApprovalState::Consumed),
        _ => Err(AiError::PersistenceFailed),
    }
}

/// Crate-level tenant predicate for approval and proposal lookups.
///
/// A principal whose token carries a tenant claim may reach only records whose
/// session scope names that exact tenant, whatever the host access policy
/// decides. A principal without a tenant claim, such as an API token, is left
/// to the host policy alone. This is the same rule the pricing and usage
/// services apply to their scopes.
pub(crate) fn principal_tenant_permits(principal: &AuthPrincipal, scope: &AiScope) -> bool {
    principal
        .tenant_id()
        .is_none_or(|tenant_id| scope.tenant_id.as_deref() == Some(tenant_id))
}

fn canonical_second(value: OffsetDateTime) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(value.unix_timestamp())
        .expect("an existing OffsetDateTime timestamp remains representable")
}

pub(super) fn map_protection(error: crate::ContentProtectionError) -> AiError {
    crate::content_protection::map_orm_protection_error("approval", error)
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use agql_auth::{
        AccessTokenMetadata, AssuranceMatchMode, AuthUser, FixedClock, MfaAcceptance,
        ResolvedPrincipal, SessionAssurance, SessionContext,
    };
    use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
    use graphql_orm::prelude::{Database, SqliteBackend};

    use crate::orm_runs::{PreparedCoordinatorCheckpoint, PreparedToolCallStart};
    use crate::{
        AiApprovalResourceBinding, AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape,
        AiRunId, AiRunServiceLimits, AiToolCallId, AiToolDescriptor, GraphqlExecutionTargetId,
        GraphqlOperationContract,
    };

    #[derive(Clone)]
    struct Resolver {
        principal: AuthPrincipal,
        clock: Arc<FixedClock>,
    }

    #[async_trait]
    impl CurrentPrincipalResolver for Resolver {
        async fn resolve(
            &self,
            reference: &PrincipalReference,
        ) -> agql_auth::AuthResult<ResolvedPrincipal> {
            ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
        }
    }

    struct AllowApprovals;

    #[async_trait]
    impl AiApprovalAccessPolicy for AllowApprovals {
        async fn can_access_approval(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _session_id: AiSessionId,
            _action: AiApprovalAction,
        ) -> bool {
            true
        }
    }

    struct ExactResourceAccess {
        denied_action: std::sync::Mutex<Option<AiApprovalAction>>,
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl AiApprovalAccessPolicy for ExactResourceAccess {
        async fn can_access_approval(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: AiSessionId,
            _: AiApprovalAction,
        ) -> bool {
            true
        }
        async fn can_access_bound_approval(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: AiSessionId,
            action: AiApprovalAction,
            evidence: &AiApprovalAccessEvidence,
        ) -> bool {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert!(!evidence.approval_id().0.is_nil());
            assert!(!evidence.execution_target_id().is_empty());
            assert!(!evidence.operation_document_hash().is_empty());
            assert_eq!(evidence.preview().action_kind, "application.change");
            evidence.resources().len() == 1
                && evidence.resources()[0].resource_type == "record"
                && evidence.resources()[0].resource_id == "resource-1"
                && evidence.resources() == evidence.preview().targets
                && *self.denied_action.lock().unwrap() != Some(action)
        }
    }

    #[tokio::test]
    async fn exact_approval_access_denial_cannot_be_bypassed_by_coarse_scope_grant() {
        let mut fixture = fixture().await;
        let policy = Arc::new(ExactResourceAccess {
            denied_action: std::sync::Mutex::new(Some(AiApprovalAction::Request)),
            calls: Default::default(),
        });
        fixture.approval_service.access_policy = policy.clone();
        let (lease, call_id) = seed_running_tool(&fixture).await;
        let (binding, preview) = approval_binding(&fixture, &lease, call_id);
        let expiry = fixture.now + Duration::minutes(10);
        assert!(matches!(
            fixture
                .approval_service
                .request_approval(&lease, binding.clone(), preview.clone(), expiry, false)
                .await,
            Err(AiError::Forbidden)
        ));
        assert!(
            AiApprovalRecord::query(fixture.database.pool())
                .limit(1)
                .fetch_all()
                .await
                .unwrap()
                .is_empty()
        );
        *policy.denied_action.lock().unwrap() = None;
        let wait = fixture
            .approval_service
            .request_approval(&lease, binding.clone(), preview.clone(), expiry, false)
            .await
            .unwrap();
        let id = wait.approval_id();
        *policy.denied_action.lock().unwrap() = Some(AiApprovalAction::Read);
        assert!(
            fixture
                .approval_service
                .approval(&fixture.principal, id)
                .await
                .unwrap()
                .is_none()
        );
        let page = KeysetConnectionInput {
            first: Some(10),
            ..Default::default()
        }
        .validate(10, 20)
        .unwrap();
        assert!(
            fixture
                .approval_service
                .approvals(&fixture.principal, lease.session_id(), page)
                .await
                .unwrap()
                .edges
                .is_empty()
        );
        *policy.denied_action.lock().unwrap() = None;
        let view = fixture
            .approval_service
            .approval(&fixture.principal, id)
            .await
            .unwrap()
            .unwrap();
        *policy.denied_action.lock().unwrap() = Some(AiApprovalAction::Decide);
        assert!(
            fixture
                .approval_service
                .decide_approval(
                    &fixture.principal,
                    DecideAiApprovalInput {
                        id: id.0,
                        decision: AiApprovalDecision::Approve,
                        expected_version: view.row_version
                    }
                )
                .await
                .is_err()
        );
        assert_eq!(
            AiApprovalRecord::find_by_id(&fixture.database, &id.0)
                .await
                .unwrap()
                .unwrap()
                .state,
            "pending"
        );
        *policy.denied_action.lock().unwrap() = None;
        let approved = fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: id.0,
                    decision: AiApprovalDecision::Approve,
                    expected_version: view.row_version,
                },
            )
            .await
            .unwrap();
        *policy.denied_action.lock().unwrap() = Some(AiApprovalAction::Revoke);
        assert!(
            fixture
                .approval_service
                .revoke_approval(
                    &fixture.principal,
                    RevokeAiApprovalInput {
                        id: id.0,
                        expected_version: approved.row_version
                    }
                )
                .await
                .is_err()
        );
        assert_eq!(
            AiApprovalRecord::find_by_id(&fixture.database, &id.0)
                .await
                .unwrap()
                .unwrap()
                .state,
            "approved"
        );
        let claim = fixture
            .run_service
            .claim_next_approved("exact-access-worker")
            .await
            .unwrap()
            .unwrap();
        *policy.denied_action.lock().unwrap() = Some(AiApprovalAction::Consume);
        assert!(matches!(
            fixture
                .approval_service
                .consume_approval(claim.lease(), id, &binding, &preview)
                .await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(
            AiApprovalRecord::find_by_id(&fixture.database, &id.0)
                .await
                .unwrap()
                .unwrap()
                .consumed_uses,
            0
        );
        *policy.denied_action.lock().unwrap() = None;
        fixture
            .approval_service
            .consume_approval(claim.lease(), id, &binding, &preview)
            .await
            .unwrap();
        assert_eq!(
            AiApprovalRecord::find_by_id(&fixture.database, &id.0)
                .await
                .unwrap()
                .unwrap()
                .consumed_uses,
            1
        );
    }

    #[tokio::test]
    async fn retained_approval_preview_must_verify_before_exact_access_hook() {
        let mut fixture = fixture().await;
        let (wait, _) = request_wait(&fixture, fixture.now + Duration::minutes(10)).await;
        let policy = Arc::new(ExactResourceAccess {
            denied_action: std::sync::Mutex::new(None),
            calls: Default::default(),
        });
        fixture.approval_service.access_policy = policy.clone();
        let id = wait.approval_id().0;
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.update_by_id::<AiApprovalRecord>(
                        &id,
                        UpdateAiApprovalRecordInput {
                            action_preview_hash: Some("0".repeat(64)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .unwrap();
        assert!(
            fixture
                .approval_service
                .approval(&fixture.principal, AiApprovalId(id))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(policy.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    struct Protection(AiScope);

    #[async_trait]
    impl AiContentProtectionPolicyResolver for Protection {
        async fn resolve(
            &self,
            _principal: &AuthPrincipal,
            scope: &AiScope,
        ) -> Result<AiContentProtectionPolicy, AiError> {
            if scope != &self.0 {
                return Err(AiError::Forbidden);
            }
            Ok(AiContentProtectionPolicy {
                scope: scope.clone(),
                mode: crate::AiContentProtectionMode::DatabaseManaged,
                key_policy_reference: None,
                version: 1,
                ready: true,
            })
        }
    }

    struct WaitPolicy {
        may_continue: bool,
    }

    #[async_trait]
    impl AiApprovalWaitReconciliationPolicy for WaitPolicy {
        async fn evaluate_wait(
            &self,
            _principal: &AuthPrincipal,
            _context: &AiApprovalWaitPolicyContext,
        ) -> Result<AiApprovalWaitPolicyDecision, AiError> {
            if self.may_continue {
                AiApprovalWaitPolicyDecision::continue_waiting("wait-policy-v1")
            } else {
                AiApprovalWaitPolicyDecision::cancel("wait-policy-v1")
            }
        }
    }

    struct Fixture {
        database: Database<SqliteBackend>,
        run_service: OrmAiRunService,
        approval_service: OrmAiApprovalService,
        reconciliation_service: OrmAiApprovalWaitReconciliationService,
        clock: Arc<FixedClock>,
        principal: AuthPrincipal,
        scope: AiScope,
        now: OffsetDateTime,
        operation: GraphqlOperationContract,
        tool_fingerprint: String,
    }

    async fn fixture() -> Fixture {
        fixture_with_wait_policy(true).await
    }

    async fn migrated_database() -> Database<SqliteBackend> {
        let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        let module = crate::AiSchemaModule;
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "ai-approval-test-v1",
                "AI approval lifecycle test",
                module.entities(),
            )
            .await
            .expect("AI approval schema should plan");
        database
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .expect("AI approval schema should apply to in-memory SQLite");
        database
    }

    async fn fixture_with_wait_policy(may_continue: bool) -> Fixture {
        let database = migrated_database().await;
        crate::orm_runtime_recovery::open_test_epoch(&database).await;
        fixture_on(database, may_continue, None).await
    }

    const STATIC_TOOL_SDL: &str = r#"
type Query { status: String }
type Mutation { applyReviewedChange(id: ID!): Record! }
type Record { id: ID! }
"#;

    async fn fixture_on(
        database: Database<SqliteBackend>,
        may_continue: bool,
        principal: Option<AuthPrincipal>,
    ) -> Fixture {
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
            .expect("fixed test timestamp should be valid");
        let assurance = SessionAssurance::new(
            now,
            ["otp", "pwd"],
            Some("urn:test:loa:2".to_owned()),
            Some("test".to_owned()),
            MfaAcceptance::Satisfied,
        )
        .expect("test assurance should validate");
        let principal = principal.unwrap_or_else(|| {
            AuthPrincipal::from(
                AuthUser::new("approval-user".to_owned(), Uuid::new_v4())
                    .with_session(SessionContext::default().with_assurance(assurance))
                    .with_token_claims(AccessTokenMetadata {
                        expires_at: Some(
                            time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                        ),
                        tenant_id: Some("tenant-approval".to_owned()),
                        auth_time: Some(now.unix_timestamp()),
                        amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                        acr: Some("urn:test:loa:2".to_owned()),
                        ..AccessTokenMetadata::default()
                    }),
            )
        });
        let scope = AiScope::new("tenant", "tenant-approval").with_tenant_id("tenant-approval");
        let run_limits = AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8)
            .expect("test run limits should validate");
        let clock = Arc::new(FixedClock::new(now));
        let run_service = OrmAiRunService::new(database.clone(), clock.clone(), run_limits);
        let disclosure = AiDisclosureSchema::new(
            "approval-result-v1",
            AiDisclosureShape::object(
                AiDisclosureRule::exportable(crate::DataClassification::Internal),
                [(
                    "id".to_owned(),
                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                        crate::DataClassification::Internal,
                    )),
                )],
            ),
        )
        .expect("test disclosure should validate");
        let document =
            "mutation ApplyReviewedChange($id: ID!) { applyReviewedChange(id: $id) { id } }";
        let operation = GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("application-primary")
                .expect("logical target should parse"),
            crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
            "ApplyReviewedChange",
            document,
            "projection-v1",
            disclosure.fingerprint().to_owned(),
        )
        .expect("operation contract should validate");
        let descriptor = AiToolDescriptor::new(
            "application.change",
            "Apply one supervised reviewed change",
            AiToolOperationKind::Mutation,
            document,
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {"id": {"type": "string"}},
                "required": ["id"],
                "additionalProperties": false
            }),
        )
        .expect("test tool descriptor should validate")
        .with_result_projection("projection-v1")
        .with_graphql_contract(operation.clone())
        .with_maturity(ToolMaturity::SupervisedWrite)
        .with_risk(AiToolRisk::HighImpact, crate::AiApprovalRule::OneShot);
        let tool_fingerprint = descriptor.fingerprint.clone();
        let mut tool_catalog = AiToolCatalog::new();
        tool_catalog
            .register_with_disclosure(STATIC_TOOL_SDL, descriptor, disclosure)
            .expect("supervised tool should register");
        let approval_service = OrmAiApprovalService::new(
            database.clone(),
            run_service.clone(),
            Arc::new(Resolver {
                principal: principal.clone(),
                clock: clock.clone(),
            }),
            Arc::new(AllowApprovals),
            Arc::new(tool_catalog),
            // Every fixture approval is HighImpact, so every decision needs
            // step-up; two hours covers the waits these tests simulate.
            RecentMfaPolicy {
                maximum_age: Duration::hours(2),
                clock_skew: Duration::seconds(30),
                allowed_amr: vec!["otp".to_owned()],
                allowed_acr: vec!["urn:test:loa:2".to_owned()],
                required_amr: Vec::new(),
                required_context: None,
                match_mode: AssuranceMatchMode::All,
            },
            Arc::new(Protection(scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            clock.clone(),
        );
        let reconciliation_service = OrmAiApprovalWaitReconciliationService::new(
            database.clone(),
            run_service.clone(),
            Arc::new(Resolver {
                principal: principal.clone(),
                clock: clock.clone(),
            }),
            Arc::new(WaitPolicy { may_continue }),
            Arc::new(Protection(scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            clock.clone(),
        )
        .with_limits(
            AiApprovalWaitReconciliationLimits::new(
                Duration::minutes(5),
                Duration::days(3_650),
                16,
            )
            .expect("test approval-wait limits should validate"),
        );
        Fixture {
            database,
            run_service,
            approval_service,
            reconciliation_service,
            clock,
            principal,
            scope,
            now,
            operation,
            tool_fingerprint,
        }
    }

    async fn seed_running_tool(fixture: &Fixture) -> (AiRunLease, AiToolCallId) {
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let message_id = Uuid::new_v4();
        AiSessionRecord::insert(
            &fixture.database,
            CreateAiSessionRecordInput {
                execution_selection: None,
                id: session_id.0,
                owner_principal_kind: "user".to_owned(),
                owner_subject: fixture.principal.subject().to_owned(),
                tenant_id: fixture.scope.tenant_id.clone(),
                scope_kind: fixture.scope.kind.clone(),
                scope_id: fixture.scope.id.clone(),
                title: "Approval test".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "active".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: fixture.now.unix_timestamp(),
                archived_at: None,
                deleted_at: None,
            },
        )
        .await
        .expect("test session should seed");
        AiRunRecord::insert(
            &fixture.database,
            CreateAiRunRecordInput {
                recovery_epoch_id: None,
                execution_selection: None,
                id: run_id.0,
                session_id: session_id.0,
                input_message_id: message_id,
                principal_reference: serde_json::to_value(fixture.principal.reference())
                    .expect("principal reference should serialize"),
                state: "queued".to_owned(),
                attempt_id: None,
                lease_owner: None,
                lease_generation: 0,
                lease_expires_at: None,
                lease_heartbeat_at: None,
                retry_count: 0,
                next_attempt_at: Some(fixture.now.unix_timestamp()),
                error_code: None,
                latest_checkpoint_id: None,
                cancellation_request_id: None,
                cancellation_requested_at: None,
                recovery_examined_at: 0,
            },
        )
        .await
        .expect("test run should seed");
        let lease = fixture
            .run_service
            .claim_next("approval-worker")
            .await
            .expect("claim should succeed")
            .expect("test run should be claimable");
        let lease = fixture
            .run_service
            .start(&lease)
            .await
            .expect("run should start");
        let budget_reservation = AiBudgetReservationRecord::insert(
            &fixture.database,
            CreateAiBudgetReservationRecordInput {
                budget_counter_ids: serde_json::json!([]),
                scope_kind: fixture.scope.kind.clone(),
                scope_id: fixture.scope.id.clone(),
                tenant_id: fixture.scope.tenant_id.clone(),
                principal_kind: "user".to_owned(),
                principal_subject: fixture.principal.subject().to_owned(),
                session_id: lease.session_id().0,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: "local_harness".to_owned(),
                provider_model: "approval-test".to_owned(),
                reasoning_effort: "unspecified".to_owned(),
                pricing_policy_version: "approval-pricing-v1".to_owned(),
                reserved_input_tokens: 1,
                reserved_output_tokens: 1,
                reserved_tool_units: 1,
                reserved_image_units: 0,
                reserved_cost_microunits: 1,
                reserved_runs: 1,
                actual_input_tokens: Some(1),
                actual_cached_input_tokens: Some(0),
                actual_output_tokens: Some(1),
                actual_tool_units: Some(1),
                actual_image_units: Some(0),
                actual_cost_microunits: Some(1),
                actual_runs: Some(1),
                idempotency_key: format!("approval-provider-turn-{}", lease.run_id().0),
                state: "committed".to_owned(),
                expires_at: (fixture.clock.now() + Duration::hours(1)).unix_timestamp(),
                reconciled_at: Some(fixture.clock.now().unix_timestamp()),
                settlement_examined_at: 0,
            },
        )
        .await
        .expect("committed approval-test budget should insert");
        let checkpoint_id = Uuid::new_v4();
        let protected_state = serde_json::json!({
            "protection": "database_managed",
            "value": {"providerTurn": 1}
        });
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            checkpoint_id,
            "provider_turn_persisted",
            "local_harness",
            "approval-test",
            Some("approval-response-1"),
            budget_reservation.id,
            &protected_state,
        )
        .expect("approval provider checkpoint should hash");
        let lease = fixture
            .run_service
            .append_coordinator_checkpoint(
                &lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: None,
                    id: checkpoint_id,
                    checkpoint_kind: "provider_turn_persisted".to_owned(),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "approval-test".to_owned(),
                    provider_response_id: Some("approval-response-1".to_owned()),
                    retained_response_profile: None,
                    budget_reservation_id: budget_reservation.id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: Vec::new(),
                },
            )
            .await
            .expect("approval provider checkpoint should commit");
        let tool_call_id = AiToolCallId::new();
        fixture
            .run_service
            .begin_tool_call(
                &lease,
                PreparedToolCallStart {
                    execution_provenance: None,
                    native_preflight_refusal: None,
                    id: tool_call_id.0,
                    provider_call_key: format!("approval-provider-call-{}", tool_call_id.0),
                    provider_call_id: format!("provider-call-{}", tool_call_id.0),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "approval-test".to_owned(),
                    provider_response_id: Some("approval-response-1".to_owned()),
                    budget_reservation_id: budget_reservation.id,
                    provider_turn_index: 0,
                    tool_call_index: 0,
                    tool_id: "application.change".to_owned(),
                    tool_fingerprint: fixture.tool_fingerprint.clone(),
                    provider_tool_id: None,
                    provider_tool_fingerprint: None,
                    protected_arguments: serde_json::json!({"protection": "database_managed", "value": {"id": "resource-1"}}),
                    argument_hash: "argument-hash-v1".to_owned(),
                    risk: "high_impact".to_owned(),
                    idempotency_key: Some(tool_call_id.0.to_string()),
                    correlation_id: "approval-correlation".to_owned(),
                    causation_id: "approval-causation".to_owned(),
                    delegation_reference: None,
                    started_event: None,
                    expected_owner_principal_kind: "user".to_owned(),
                    expected_owner_subject: fixture.principal.subject().to_owned(),
                    expected_scope_kind: fixture.scope.kind.clone(),
                    expected_scope_id: fixture.scope.id.clone(),
                    expected_tenant_id: fixture.scope.tenant_id.clone(),
                },
            )
            .await
            .expect("consequential tool call should stage");
        (lease, tool_call_id)
    }

    fn approval_binding(
        fixture: &Fixture,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
    ) -> (AiApprovalBinding, AiCanonicalActionPreview) {
        let resource = AiApprovalResourceBinding {
            resource_type: "record".to_owned(),
            resource_id: "resource-1".to_owned(),
            expected_version: "version-7".to_owned(),
        };
        let preview = AiCanonicalActionPreview {
            action_kind: "application.change".to_owned(),
            title: "Apply one reviewed change".to_owned(),
            targets: vec![resource.clone()],
            details: serde_json::json!({"changedFields": ["title"]}),
        };
        let binding = AiApprovalBinding {
            tool_call_id,
            session_id: lease.session_id(),
            scope: fixture.scope.clone(),
            tool_fingerprint: fixture.tool_fingerprint.clone(),
            argument_hash: "argument-hash-v1".to_owned(),
            operation: fixture.operation.clone(),
            principal_reference_fingerprint: AiApprovalBinding::principal_fingerprint(
                lease.principal_reference(),
            ),
            delegated_actor_subject: None,
            delegation_reference: None,
            policy_version: "policy-v1".to_owned(),
            authorization_state_digest: "auth-state-v1".to_owned(),
            resources: vec![resource],
            preview_hash: preview.stable_hash(),
            broker_origin: None,
        };
        (binding, preview)
    }

    async fn request_wait(
        fixture: &Fixture,
        expires_at: OffsetDateTime,
    ) -> (AiRequestedApproval, AiToolCallId) {
        let (lease, tool_call_id) = seed_running_tool(fixture).await;
        let (binding, preview) = approval_binding(fixture, &lease, tool_call_id);
        let requested = fixture
            .approval_service
            .request_approval(&lease, binding, preview, expires_at, false)
            .await
            .expect("approval request should park the run");
        (requested, tool_call_id)
    }

    #[tokio::test]
    async fn reconciliation_preserves_live_wait_consumption_and_heartbeat() {
        let mut fixture = fixture().await;
        let host_limit = graphql_orm::graphql::orm::PaginationConfig::explicit_only(1);
        fixture
            .reconciliation_service
            .database
            .set_pagination_config(host_limit);
        fixture
            .reconciliation_service
            .host_database
            .set_pagination_config(host_limit);
        fixture.reconciliation_service.limits = AiApprovalWaitReconciliationLimits::new(
            Duration::minutes(5),
            Duration::days(3_650),
            256,
        )
        .unwrap();
        let (requested, tool_call_id) =
            request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        let report = fixture
            .reconciliation_service
            .reconcile_waits("observer")
            .await
            .unwrap();
        assert_eq!(report.still_waiting, 1);
        assert_eq!(
            fixture
                .reconciliation_service
                .database()
                .pagination_config(),
            host_limit
        );
        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .unwrap()
            .unwrap();
        fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: view.row_version,
                },
            )
            .await
            .unwrap();
        let (binding, preview) = approval_binding(&fixture, requested.lease(), tool_call_id);
        let consumed = fixture
            .approval_service
            .consume_approval(
                requested.lease(),
                requested.approval_id(),
                &binding,
                &preview,
            )
            .await
            .expect("valid waits retain their original fence");
        // Heartbeats accept leased/running claims; consumption returns the resumed
        // running fence derived from the unchanged approval-wait lease.
        fixture
            .run_service
            .heartbeat(consumed.lease())
            .await
            .expect("the resumed worker can still heartbeat after reconciliation");
    }

    #[tokio::test]
    async fn an_unresolvable_wait_rotates_and_does_not_block_a_denied_wait() {
        for (expired, expired_lease) in [(true, false), (false, false), (false, true)] {
            let fixture = fixture().await;
            let (first, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
            let (second, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
            let left = AiRunRecord::find_by_id(&fixture.database, &first.lease().run_id().0)
                .await
                .unwrap()
                .unwrap();
            let right = AiRunRecord::find_by_id(&fixture.database, &second.lease().run_id().0)
                .await
                .unwrap()
                .unwrap();
            let (bad, denied) = if (left.created_at, left.id) < (right.created_at, right.id) {
                (first, second)
            } else {
                (second, first)
            };
            let view = fixture
                .approval_service
                .approval(&fixture.principal, denied.approval_id())
                .await
                .unwrap()
                .unwrap();
            fixture
                .approval_service
                .decide_approval(
                    &fixture.principal,
                    DecideAiApprovalInput {
                        id: view.id,
                        decision: AiApprovalDecision::Deny,
                        expected_version: view.row_version,
                    },
                )
                .await
                .unwrap();
            let mut reference = fixture.principal.reference();
            if expired {
                reference.expires_at = Some(fixture.now - Duration::seconds(1));
            } else {
                reference.subject = "unresolvable-owner".into();
            }
            AiRunRecord::update_by_id(
                &fixture.database,
                &bad.lease().run_id().0,
                UpdateAiRunRecordInput {
                    principal_reference: Some(serde_json::to_value(reference).unwrap()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let mut host = fixture.database.clone();
            host.set_field_policy(crate::custody_field_policy::tests::DenyEverything);
            let reconciler = OrmAiApprovalWaitReconciliationService::new(
                host,
                fixture.run_service.clone(),
                Arc::new(Resolver {
                    principal: fixture.principal.clone(),
                    clock: fixture.clock.clone(),
                }),
                Arc::new(WaitPolicy { may_continue: true }),
                Arc::new(Protection(fixture.scope.clone())),
                Arc::new(crate::DatabaseManagedContentProtector),
                fixture.clock.clone(),
            )
            .with_limits(
                AiApprovalWaitReconciliationLimits::new(
                    Duration::minutes(5),
                    Duration::days(3_650),
                    1,
                )
                .unwrap(),
            );
            if expired_lease {
                fixture.clock.advance_seconds(3_601);
            }
            let before = AiRunRecord::find_by_id(&fixture.database, &bad.lease().run_id().0)
                .await
                .unwrap()
                .unwrap();
            assert!(reconciler.reconcile_waits("first").await.is_ok());
            let after = AiRunRecord::find_by_id(&fixture.database, &before.id)
                .await
                .unwrap()
                .unwrap();
            if expired_lease {
                assert!(after.recovery_examined_at > 0);
                // Simulate a restarted reconciler: durable failed-candidate order survives it.
                *reconciler.scan_cursor.lock().unwrap() = None;
            } else {
                assert_eq!(
                    after.row_version, before.row_version,
                    "even a failed candidate keeps its active worker fence"
                );
            }
            let next = reconciler.reconcile_waits("next").await.unwrap();
            assert_eq!(next.cancelled_denied, 1);
        }
    }

    #[tokio::test]
    async fn approval_wait_reconciliation_leaves_current_waits_parked_and_cancels_denials_once() {
        let fixture = fixture().await;
        let (requested, tool_call_id) =
            request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        let waiting = fixture
            .reconciliation_service
            .reconcile_waits("approval-wait-observer")
            .await
            .expect("current pending wait should reconcile");
        assert_eq!(waiting.still_waiting, 1, "{waiting:?}");
        assert_eq!(waiting.cancelled_denied, 0);
        fixture.clock.advance_seconds(3_601);
        let waiting_after_lease_expiry = fixture
            .reconciliation_service
            .reconcile_waits("approval-wait-observer-after-expiry")
            .await
            .expect("valid wait should remain parked without a heartbeat");
        assert_eq!(waiting_after_lease_expiry.still_waiting, 1);
        fixture
            .run_service
            .recover_expired_leases()
            .await
            .expect("generic recovery should exclude live approval waits");
        let parked = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
            .await
            .expect("parked run lookup should succeed")
            .expect("parked run should remain durable");
        assert_eq!(parked.state, "waiting_approval");

        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .expect("pending approval read should succeed")
            .expect("pending approval should remain visible");
        fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Deny,
                    expected_version: view.row_version,
                },
            )
            .await
            .expect("approval denial should persist");

        let first = fixture.reconciliation_service.clone();
        let second = fixture.reconciliation_service.clone();
        let (first_report, second_report) = tokio::join!(
            first.reconcile_waits("approval-wait-worker-a"),
            second.reconcile_waits("approval-wait-worker-b")
        );
        let first_report = first_report.expect("first concurrent reconciler should stay safe");
        let second_report = second_report.expect("second concurrent reconciler should stay safe");
        assert_eq!(
            first_report.cancelled_denied + second_report.cancelled_denied,
            1
        );

        let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
            .await
            .expect("cancelled run lookup should succeed")
            .expect("cancelled run should remain durable");
        assert_eq!(run.state, "cancelled");
        assert!(run.lease_owner.is_none());
        assert!(run.lease_expires_at.is_none());
        assert_eq!(run.error_code.as_deref(), Some("approval_denied"));
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .expect("cancelled tool-call lookup should succeed")
            .expect("cancelled tool call should remain durable");
        assert_eq!(call.state, "approval_denied");
        assert!(call.completed_at.is_some());
        let step = AiRunStepRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .expect("cancelled run-step lookup should succeed")
            .expect("cancelled run step should remain durable");
        assert_eq!(step.state, "approval_denied");
        assert_eq!(step.error_code.as_deref(), Some("approval_denied"));
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("denied approval lookup should succeed")
            .expect("denied approval should remain durable");
        assert_eq!(approval.state, "denied");

        let (events, inbox_events, audits, outcomes) = fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let events = tx
                        .query::<AiSessionEventRecord>()
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let audits = tx
                        .query::<AiAuditEventRecord>()
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let inbox_events = tx
                        .query::<AiInboxEventRecord>()
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let outcomes = tx
                        .query::<AiRunAttemptOutcomeRecord>()
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((events, inbox_events, audits, outcomes))
                })
            })
            .await
            .expect("reconciliation facts should be readable");
        assert_eq!(
            events
                .iter()
                .filter(|event| event.event_type == "approval_wait_reconciled")
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.event_type == "run_cancelled")
                .count(),
            1
        );
        assert_eq!(
            inbox_events
                .iter()
                .filter(|event| event.event_type == "run_cancelled")
                .count(),
            1
        );
        assert_eq!(
            audits
                .iter()
                .filter(|audit| {
                    audit.action == "ai.run.approval_wait_reconcile"
                        && audit.reason_code == "approval_denied"
                })
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| {
                    outcome.run_id == requested.lease().run_id().0
                        && outcome.outcome_code == "approval_denied"
                })
                .count(),
            1
        );
        assert!(
            fixture
                .run_service
                .claim_next_approved("approval-wait-resume-probe")
                .await
                .expect("resume probe should remain safe")
                .is_none()
        );
    }

    #[tokio::test]
    async fn approval_wait_reconciliation_expires_stale_pending_authority() {
        let fixture = fixture().await;
        let (requested, tool_call_id) =
            request_wait(&fixture, fixture.now + Duration::seconds(1)).await;
        fixture.clock.advance_seconds(2);
        let report = fixture
            .reconciliation_service
            .reconcile_waits("approval-expiry-worker")
            .await
            .expect("expired pending wait should reconcile");
        assert_eq!(report.cancelled_expired, 1);
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("expired approval lookup should succeed")
            .expect("expired approval should remain durable");
        assert_eq!(approval.state, "expired");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .expect("expired call lookup should succeed")
            .expect("expired call should remain durable");
        assert_eq!(call.state, "approval_expired");
        let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
            .await
            .expect("expired run lookup should succeed")
            .expect("expired run should remain durable");
        assert_eq!(run.state, "cancelled");
        assert_eq!(run.error_code.as_deref(), Some("approval_expired"));
    }

    #[tokio::test]
    async fn approval_wait_reconciliation_cancels_revoked_authority() {
        let fixture = fixture().await;
        let (requested, tool_call_id) =
            request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
        let pending = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .expect("pending approval read should succeed")
            .expect("pending approval should remain visible");
        let approved = fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: pending.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: pending.row_version,
                },
            )
            .await
            .expect("approval should persist");
        fixture
            .approval_service
            .revoke_approval(
                &fixture.principal,
                RevokeAiApprovalInput {
                    id: approved.id,
                    expected_version: approved.row_version,
                },
            )
            .await
            .expect("revocation should persist");
        let report = fixture
            .reconciliation_service
            .reconcile_waits("approval-revocation-worker")
            .await
            .expect("revoked wait should reconcile");
        assert_eq!(report.cancelled_revoked, 1);
        let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
            .await
            .expect("revoked run lookup should succeed")
            .expect("revoked run should remain durable");
        assert_eq!(run.state, "cancelled");
        assert_eq!(run.error_code.as_deref(), Some("approval_revoked"));
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .expect("revoked call lookup should succeed")
            .expect("revoked call should remain durable");
        assert_eq!(call.state, "approval_revoked");
    }

    #[tokio::test]
    async fn approval_wait_reconciliation_enforces_the_deployment_cutoff() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
        fixture.clock.advance_seconds(2);
        let reconciler = fixture.reconciliation_service.clone().with_limits(
            AiApprovalWaitReconciliationLimits::new(Duration::minutes(5), Duration::seconds(1), 16)
                .expect("cutoff test limits should validate"),
        );
        let report = reconciler
            .reconcile_waits("approval-cutoff-worker")
            .await
            .expect("deployment-cutoff wait should reconcile");
        assert_eq!(report.cancelled_expired, 1);
        let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
            .await
            .expect("cutoff run lookup should succeed")
            .expect("cutoff run should remain durable");
        assert_eq!(run.state, "cancelled");
        assert_eq!(run.error_code.as_deref(), Some("approval_wait_cutoff"));
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("cutoff approval lookup should succeed")
            .expect("cutoff approval should remain durable");
        assert_eq!(approval.state, "expired");
    }

    #[tokio::test]
    async fn approval_wait_reconciliation_applies_current_scope_policy_without_resuming() {
        let fixture = fixture_with_wait_policy(false).await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
        let report = fixture
            .reconciliation_service
            .reconcile_waits("approval-policy-worker")
            .await
            .expect("policy-cancelled wait should reconcile");
        assert_eq!(report.cancelled_policy, 1, "{report:?}");
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("policy-expired approval lookup should succeed")
            .expect("policy-expired approval should remain durable");
        assert_eq!(approval.state, "expired");
        let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
            .await
            .expect("policy-cancelled run lookup should succeed")
            .expect("policy-cancelled run should remain durable");
        assert_eq!(run.state, "cancelled");
        assert_eq!(
            run.error_code.as_deref(),
            Some("approval_wait_policy_cancelled")
        );
    }

    #[tokio::test]
    async fn approval_wait_reconciliation_closes_malformed_linkage_without_touching_authority() {
        let fixture = fixture().await;
        let (requested, tool_call_id) =
            request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
        let run_id = requested.lease().run_id().0;
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let run = tx
                        .find_by_id::<AiRunRecord>(&run_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &run.id,
                            run.row_version,
                            AiRunRecordWhereInput::default(),
                            UpdateAiRunRecordInput {
                                latest_checkpoint_id: Some(None),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        Ok(())
                    } else {
                        Err(OrmPublicError::new(OrmErrorCode::Conflict))
                    }
                })
            })
            .await
            .expect("test should remove the checkpoint linkage atomically");

        let report = fixture
            .reconciliation_service
            .reconcile_waits("approval-recovery-worker")
            .await
            .expect("malformed approval wait should close for recovery");
        assert_eq!(report.recovery_required, 1);
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .expect("recovery run lookup should succeed")
            .expect("recovery run should remain durable");
        assert_eq!(run.state, "recovery_required");
        assert_eq!(
            run.error_code.as_deref(),
            Some("approval_wait_linkage_invalid")
        );
        // The run left its wait for good, so its approval closes with it and
        // can no longer be approved into a stranded handoff.
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("closed approval lookup should succeed")
            .expect("closed approval should remain durable");
        assert_eq!(approval.state, "expired");
        assert_eq!(approval.consumed_uses, 0);
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .expect("untouched call lookup should succeed")
            .expect("untouched call should remain durable");
        assert_eq!(call.state, "waiting_approval");
        assert!(call.completed_at.is_none());
    }

    struct AllowSessions;

    #[async_trait]
    impl crate::AiAccessPolicy for AllowSessions {
        async fn can_access_scope(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: crate::AiSessionAction,
        ) -> crate::AiAccessDecision {
            crate::AiAccessDecision::allow("approval-exit-test", "v1")
        }

        async fn can_access_session(
            &self,
            _principal: &AuthPrincipal,
            _session_id: crate::AiSessionId,
            _action: crate::AiSessionAction,
        ) -> crate::AiAccessDecision {
            crate::AiAccessDecision::allow("approval-exit-test", "v1")
        }
    }

    /// Adds a second call of the same run waiting on its own pending approval.
    async fn add_second_waiting_approval(
        fixture: &Fixture,
        requested: &AiRequestedApproval,
        first_call: AiToolCallId,
    ) -> Uuid {
        let call = AiToolCallRecord::find_by_id(&fixture.database, &first_call.0)
            .await
            .unwrap()
            .unwrap();
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .unwrap()
            .unwrap();
        let call_id = Uuid::new_v4();
        let approval_id = Uuid::new_v4();
        AiToolCallRecord::insert(
            &fixture.database,
            crate::persistence::CreateAiToolCallRecordInput {
                id: call_id,
                run_id: call.run_id,
                provider_call_key: format!("second-{call_id}"),
                provider_call_id: format!("second-{call_id}"),
                provider_kind: call.provider_kind.clone(),
                provider_model: call.provider_model.clone(),
                provider_response_id: call.provider_response_id.clone(),
                budget_reservation_id: call.budget_reservation_id,
                provider_turn_index: call.provider_turn_index,
                tool_call_index: call.tool_call_index + 1,
                tool_id: call.tool_id.clone(),
                tool_fingerprint: call.tool_fingerprint.clone(),
                provider_tool_id: None,
                provider_tool_fingerprint: None,
                execution_provenance: None,
                protected_arguments: None,
                argument_hash: call.argument_hash.clone(),
                protected_result: None,
                protected_result_source: None,
                payload_purged_at: None,
                risk: call.risk.clone(),
                authorization_code: None,
                authorization_policy_version: None,
                authorization_state_digest: None,
                disclosure_schema_fingerprint: None,
                result_classification: None,
                result_egress_decision_id: None,
                result_egress_manifest_hash: None,
                application_audit_ref: None,
                approval_id: Some(approval_id),
                idempotency_key: None,
                correlation_id: None,
                causation_id: None,
                delegation_reference: None,
                lease_generation: call.lease_generation,
                state: "waiting_approval".to_owned(),
                completed_at: None,
            },
        )
        .await
        .expect("second waiting call should insert");
        AiApprovalRecord::insert(
            &fixture.database,
            crate::persistence::CreateAiApprovalRecordInput {
                id: approval_id,
                tool_call_id: call_id,
                session_id: approval.session_id,
                principal_subject: approval.principal_subject.clone(),
                principal_reference_fingerprint: approval.principal_reference_fingerprint.clone(),
                delegated_actor_subject: None,
                delegation_reference: None,
                argument_hash: approval.argument_hash.clone(),
                tool_fingerprint: approval.tool_fingerprint.clone(),
                binding_hash: approval.binding_hash.clone(),
                execution_target_id: approval.execution_target_id.clone(),
                target_schema_fingerprint: approval.target_schema_fingerprint.clone(),
                operation_name: approval.operation_name.clone(),
                operation_document_hash: approval.operation_document_hash.clone(),
                result_projection_fingerprint: approval.result_projection_fingerprint.clone(),
                disclosure_schema_fingerprint: approval.disclosure_schema_fingerprint.clone(),
                policy_version: approval.policy_version.clone(),
                authorization_state_digest: approval.authorization_state_digest.clone(),
                protected_resource_bindings: None,
                protected_action_preview: None,
                payload_purged_at: None,
                action_preview_hash: approval.action_preview_hash.clone(),
                state: "pending".to_owned(),
                recent_mfa_required: false,
                approver_subject: None,
                expires_at: approval.expires_at,
                decided_at: None,
                maximum_uses: 1,
                consumed_uses: 0,
                consumed_at: None,
            },
        )
        .await
        .expect("second pending approval should insert");
        approval_id
    }

    #[tokio::test]
    async fn every_exit_from_an_approval_wait_closes_all_open_approvals_of_the_run() {
        for exit in ["finish_failed", "two_waiting_calls", "cancel", "lease_loss"] {
            let fixture = fixture().await;
            let (requested, tool_call_id) =
                request_wait(&fixture, fixture.now + Duration::hours(3)).await;
            let run_id = requested.lease().run_id().0;
            let mut approvals = vec![requested.approval_id().0];
            if exit == "two_waiting_calls" {
                approvals
                    .push(add_second_waiting_approval(&fixture, &requested, tool_call_id).await);
            }
            match exit {
                "finish_failed" | "two_waiting_calls" => fixture
                    .run_service
                    .finish(
                        requested.lease(),
                        crate::AiRunCompletion::new(
                            crate::AiRunState::Failed,
                            "provider_failed",
                            Some("provider_failed".to_owned()),
                            None,
                        )
                        .expect("completion should validate"),
                    )
                    .await
                    .expect("a waiting run should finish as failed"),
                "cancel" => {
                    let cancellation = cancellation_service(&fixture);
                    crate::AiRunCancellationService::request_cancellation(
                        &cancellation,
                        &fixture.principal,
                        crate::CancelAiRunInput {
                            session_id: requested.lease().session_id().0,
                            run_id,
                            client_request_id: Uuid::new_v4(),
                        },
                    )
                    .await
                    .expect("the owner should cancel a waiting run");
                }
                _ => {
                    // The waiting attempt's lease is lost while it runs again.
                    force_run_state(&fixture, run_id, "running").await;
                    fixture.clock.advance_seconds(2 * 3_600);
                    let report = fixture
                        .run_service
                        .recover_expired_leases()
                        .await
                        .expect("recovery should succeed");
                    assert_eq!(report.recovery_required, 1, "{report:?}");
                }
            }
            for approval_id in approvals {
                let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(
                    !matches!(approval.state.as_str(), "pending" | "approved"),
                    "exit={exit} left approval {}",
                    approval.state
                );
                assert_eq!(approval.consumed_uses, 0);
            }
        }
    }

    fn cancellation_service(fixture: &Fixture) -> crate::OrmAiRunCancellationService {
        crate::OrmAiRunCancellationService::new(
            fixture.database.clone(),
            Arc::new(AllowSessions),
            Arc::new(Protection(fixture.scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            Arc::new(Resolver {
                principal: fixture.principal.clone(),
                clock: fixture.clock.clone(),
            }),
            fixture.clock.clone(),
            crate::AiRunCancellationLimits::default(),
            Arc::new(crate::AiRunCancellationHub::default()),
        )
    }

    async fn approval_state(fixture: &Fixture, id: crate::AiApprovalId) -> String {
        AiApprovalRecord::find_by_id(&fixture.database, &id.0)
            .await
            .unwrap()
            .unwrap()
            .state
    }

    fn is_run_not_waiting<T: std::fmt::Debug>(result: &Result<T, AiError>) -> bool {
        matches!(
            result,
            Err(AiError::InvalidInput(message)) if message == crate::AI_APPROVAL_RUN_NOT_WAITING
        )
    }

    #[tokio::test]
    async fn a_decision_that_loses_to_a_real_closure_gets_the_stable_refusal() {
        for (closure, approve_first) in [
            ("cancel", false),
            ("finish", false),
            ("cancel", true),
            ("finish", true),
        ] {
            let fixture = fixture().await;
            let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(3)).await;
            if approve_first {
                let view = fixture
                    .approval_service
                    .approval(&fixture.principal, requested.approval_id())
                    .await
                    .unwrap()
                    .unwrap();
                fixture
                    .approval_service
                    .decide_approval(
                        &fixture.principal,
                        DecideAiApprovalInput {
                            id: view.id,
                            decision: AiApprovalDecision::Approve,
                            expected_version: view.row_version,
                        },
                    )
                    .await
                    .expect("a waiting run's approval should be approved");
            }
            // The client reads the approval before the run closes.
            let view = fixture
                .approval_service
                .approval(&fixture.principal, requested.approval_id())
                .await
                .unwrap()
                .unwrap();
            if closure == "cancel" {
                crate::AiRunCancellationService::request_cancellation(
                    &cancellation_service(&fixture),
                    &fixture.principal,
                    crate::CancelAiRunInput {
                        session_id: requested.lease().session_id().0,
                        run_id: requested.lease().run_id().0,
                        client_request_id: Uuid::new_v4(),
                    },
                )
                .await
                .expect("the owner should cancel the waiting run");
            } else {
                fixture
                    .run_service
                    .finish(
                        requested.lease(),
                        crate::AiRunCompletion::new(
                            crate::AiRunState::Failed,
                            "provider_failed",
                            Some("provider_failed".to_owned()),
                            None,
                        )
                        .unwrap(),
                    )
                    .await
                    .expect("the waiting run should finish");
            }
            assert!(!matches!(
                approval_state(&fixture, requested.approval_id())
                    .await
                    .as_str(),
                "pending" | "approved" | "resume_claimed"
            ));
            if approve_first {
                let revoked = fixture
                    .approval_service
                    .revoke_approval(
                        &fixture.principal,
                        RevokeAiApprovalInput {
                            id: view.id,
                            expected_version: view.row_version,
                        },
                    )
                    .await;
                assert!(is_run_not_waiting(&revoked), "{closure}: {revoked:?}");
            } else {
                for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
                    let decided = fixture
                        .approval_service
                        .decide_approval(
                            &fixture.principal,
                            DecideAiApprovalInput {
                                id: view.id,
                                decision,
                                expected_version: view.row_version,
                            },
                        )
                        .await;
                    assert!(is_run_not_waiting(&decided), "{closure}: {decided:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn lease_recovery_closes_a_claimed_but_unconsumed_approval() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(3)).await;
        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .unwrap()
            .unwrap();
        fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: view.row_version,
                },
            )
            .await
            .expect("approval should succeed");
        let claim = fixture
            .run_service
            .claim_next_approved("approved-worker")
            .await
            .expect("approved claim should succeed")
            .expect("the approved wait should be handed off");
        assert_eq!(claim.approval_id(), requested.approval_id());
        assert_eq!(
            approval_state(&fixture, requested.approval_id()).await,
            "resume_claimed"
        );
        // The worker dies before consuming the approval.
        fixture.clock.advance_seconds(2 * 3_600);
        let report = fixture
            .run_service
            .recover_expired_leases()
            .await
            .expect("recovery should succeed");
        assert_eq!(report.recovery_required, 1, "{report:?}");
        assert_eq!(
            approval_state(&fixture, requested.approval_id()).await,
            "expired"
        );
    }

    #[tokio::test]
    async fn malformed_lease_quarantine_closes_the_runs_approvals() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(3)).await;
        let run_id = requested.lease().run_id().0;
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.update_by_id::<AiRunRecord>(
                        &run_id,
                        UpdateAiRunRecordInput {
                            state: Some("running".to_owned()),
                            // A checkpoint pointer that names no checkpoint.
                            latest_checkpoint_id: Some(Some(Uuid::new_v4())),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .unwrap();
        fixture.clock.advance_seconds(2 * 3_600);
        let report = fixture
            .run_service
            .recover_expired_leases()
            .await
            .expect("recovery should succeed");
        assert_eq!(report.quarantined, 1, "{report:?}");
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            run.error_code.as_deref(),
            Some("lease_recovery_state_invalid")
        );
        assert_eq!(
            approval_state(&fixture, requested.approval_id()).await,
            "expired"
        );
    }

    async fn force_run_state(fixture: &Fixture, run_id: Uuid, state: &'static str) {
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.update_by_id::<AiRunRecord>(
                        &run_id,
                        UpdateAiRunRecordInput {
                            state: Some(state.to_owned()),
                            error_code: Some(Some("approval_wait_linkage_invalid".to_owned())),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .expect("test run state should commit");
    }

    #[tokio::test]
    async fn an_approval_whose_run_left_its_wait_can_neither_be_approved_nor_strand_claims() {
        let fixture = fixture().await;
        // A row written before the reconciler closed approvals with their run.
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
        let run_id = requested.lease().run_id().0;
        force_run_state(&fixture, run_id, "recovery_required").await;
        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .expect("approval read should succeed")
            .expect("approval should remain visible");
        // The tenant predicate is checked first: another tenant learns
        // nothing about the run, not even that it closed.
        let other = fixture_on(
            fixture.database.clone(),
            true,
            Some(other_tenant_principal(&fixture.principal)),
        )
        .await;
        let hidden = other
            .approval_service
            .decide_approval(
                &other.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Deny,
                    expected_version: view.row_version,
                },
            )
            .await;
        assert!(matches!(hidden, Err(AiError::NotFound)), "{hidden:?}");
        for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
            let refused = fixture
                .approval_service
                .decide_approval(
                    &fixture.principal,
                    DecideAiApprovalInput {
                        id: view.id,
                        decision,
                        expected_version: view.row_version,
                    },
                )
                .await;
            assert!(
                matches!(
                    &refused,
                    Err(AiError::InvalidInput(message))
                        if message == crate::AI_APPROVAL_RUN_NOT_WAITING
                ),
                "{refused:?}"
            );
        }

        // An approval already approved before its run closed must not fail
        // every later approved claim.
        let (stranded, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
        let view = fixture
            .approval_service
            .approval(&fixture.principal, stranded.approval_id())
            .await
            .expect("approval read should succeed")
            .expect("approval should remain visible");
        fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: view.row_version,
                },
            )
            .await
            .expect("a waiting run's approval should be approved");
        force_run_state(&fixture, stranded.lease().run_id().0, "recovery_required").await;
        let claimed = fixture
            .run_service
            .claim_next_approved("approved-claim-worker")
            .await
            .expect("a closed run's approval must not fail the approved claim scan");
        assert!(claimed.is_none());
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &stranded.approval_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approval.state, "expired");
    }

    async fn set_recent_mfa_required(fixture: &Fixture, id: Uuid, required: bool) {
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.update_by_id::<AiApprovalRecord>(
                        &id,
                        UpdateAiApprovalRecordInput {
                            recent_mfa_required: Some(required),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .expect("approval row should update");
    }

    #[tokio::test]
    async fn high_impact_approval_forces_step_up_even_when_the_caller_waives_it() {
        let fixture = fixture().await;
        let (running, tool_call_id) = seed_running_tool(&fixture).await;
        let (binding, preview) = approval_binding(&fixture, &running, tool_call_id);
        // The fixture tool is HighImpact; the caller asks for no step-up.
        let requested = fixture
            .approval_service
            .request_approval(
                &running,
                binding,
                preview,
                fixture.now + Duration::hours(4),
                false,
            )
            .await
            .expect("approval request should park the run");
        let id = requested.approval_id().0;
        let stored = AiApprovalRecord::find_by_id(&fixture.database, &id)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should be durable");
        assert!(stored.recent_mfa_required);

        // An approval staged before step-up was forced has the flag clear.
        // HighImpact risk still gates its decision and its view.
        set_recent_mfa_required(&fixture, id, false).await;
        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .expect("approval read should succeed")
            .expect("approval should remain visible");
        assert!(view.recent_mfa_required);
        // The principal's MFA is now older than the two-hour policy.
        fixture.clock.advance_seconds(3 * 3_600);
        for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
            assert!(matches!(
                fixture
                    .approval_service
                    .decide_approval(
                        &fixture.principal,
                        DecideAiApprovalInput {
                            id,
                            decision,
                            expected_version: view.row_version,
                        },
                    )
                    .await,
                Err(AiError::RecentMfaRequired)
            ));
        }
        let unchanged = AiApprovalRecord::find_by_id(&fixture.database, &id)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should be durable");
        assert_eq!(unchanged.state, "pending");
    }

    #[tokio::test]
    async fn approval_lifetime_cap_has_a_ceiling_and_a_host_configurable_default() {
        assert_eq!(
            AiApprovalServiceLimits::default().maximum_approval_lifetime(),
            AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME
        );
        assert!(AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME <= AI_APPROVAL_LIFETIME_CEILING);
        assert!(
            AiApprovalServiceLimits::new(Duration::seconds(60), AI_APPROVAL_LIFETIME_CEILING)
                .is_ok()
        );
        // Before the ceiling any positive lifetime was accepted.
        for lifetime in [
            AI_APPROVAL_LIFETIME_CEILING + Duration::seconds(1),
            Duration::days(3_650),
        ] {
            assert!(matches!(
                AiApprovalServiceLimits::new(Duration::seconds(60), lifetime),
                Err(AiError::InvalidConfiguration(_))
            ));
        }

        // The configured cap bounds every requested expiry.
        let fixture = fixture().await;
        let capped = fixture.approval_service.clone().with_limits(
            AiApprovalServiceLimits::new(Duration::seconds(60), Duration::minutes(2))
                .expect("lower cap should validate"),
        );
        let (running, tool_call_id) = seed_running_tool(&fixture).await;
        let (binding, preview) = approval_binding(&fixture, &running, tool_call_id);
        assert!(matches!(
            capped
                .request_approval(
                    &running,
                    binding.clone(),
                    preview.clone(),
                    fixture.now + Duration::minutes(2) + Duration::seconds(1),
                    true,
                )
                .await,
            Err(AiError::InvalidInput(_))
        ));
        let requested = capped
            .request_approval(
                &running,
                binding,
                preview,
                fixture.now + Duration::minutes(2),
                true,
            )
            .await
            .expect("an expiry at the cap should be accepted");
        let stored = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should be durable");
        assert_eq!(
            stored.expires_at,
            (fixture.now + Duration::minutes(2)).unix_timestamp()
        );
    }

    #[tokio::test]
    async fn approval_is_preview_bound_recent_mfa_gated_and_consumed_once() {
        let fixture = fixture().await;
        let (stale_running, stale_tool_call_id) = seed_running_tool(&fixture).await;
        let (stale_binding, stale_preview) =
            approval_binding(&fixture, &stale_running, stale_tool_call_id);
        let stale_requested = fixture
            .approval_service
            .request_approval(
                &stale_running,
                stale_binding,
                stale_preview,
                fixture.now + Duration::seconds(1),
                true,
            )
            .await
            .expect("stale approval request should park its run");
        let stale_view = fixture
            .approval_service
            .approval(&fixture.principal, stale_requested.approval_id())
            .await
            .expect("stale approval read should succeed")
            .expect("stale approval should remain visible");
        fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: stale_view.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: stale_view.row_version,
                },
            )
            .await
            .expect("stale approval should initially be approved");
        fixture.clock.advance_seconds(2);

        let (running, tool_call_id) = seed_running_tool(&fixture).await;
        let (binding, preview) = approval_binding(&fixture, &running, tool_call_id);
        let requested = fixture
            .approval_service
            .request_approval(
                &running,
                binding.clone(),
                preview.clone(),
                fixture.now + Duration::minutes(30),
                true,
            )
            .await
            .expect("approval request should park the current fence");
        assert_eq!(
            requested.lease().state(),
            crate::AiRunState::WaitingApproval
        );
        assert!(matches!(
            fixture.run_service.heartbeat(&running).await,
            Err(AiError::Conflict)
        ));

        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .expect("approval read should succeed")
            .expect("approval should remain visible");
        assert_eq!(view.state, "pending");
        let approved = fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: view.row_version,
                },
            )
            .await
            .expect("recent-MFA approval should succeed");
        assert_eq!(approved.state, "approved");

        let (first_claim, second_claim) = tokio::join!(
            fixture
                .run_service
                .claim_next_approved("approval-resume-worker-a"),
            fixture
                .run_service
                .claim_next_approved("approval-resume-worker-b")
        );
        let mut claims = Vec::new();
        for claim in [first_claim, second_claim] {
            if let Some(claim) = claim.expect("concurrent approved-wait scan should stay safe") {
                claims.push(claim);
            }
        }
        assert_eq!(claims.len(), 1);
        let resumed = claims.pop().expect("one worker should own the handoff");
        assert_eq!(resumed.approval_id(), requested.approval_id());
        assert_eq!(resumed.tool_call_id(), tool_call_id);
        assert_eq!(resumed.lease().attempt_id(), requested.lease().attempt_id());
        assert_eq!(
            resumed.lease().lease_generation(),
            requested.lease().lease_generation()
        );
        assert!(matches!(
            resumed.lease().worker_id(),
            "approval-resume-worker-a" | "approval-resume-worker-b"
        ));
        assert_eq!(resumed.lease().state(), crate::AiRunState::WaitingTool);
        let claimed_approval =
            AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
                .await
                .expect("claimed approval lookup should succeed")
                .expect("claimed approval should remain durable");
        assert_eq!(claimed_approval.state, "resume_claimed");
        let handoff_audits = fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiAuditEventRecord>()
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("handoff audit lookup should succeed");
        assert_eq!(
            handoff_audits
                .iter()
                .filter(|audit| audit.action == "ai.run.approval_resume_claimed")
                .count(),
            1
        );
        let expired =
            AiApprovalRecord::find_by_id(&fixture.database, &stale_requested.approval_id().0)
                .await
                .expect("expired approval lookup should succeed")
                .expect("expired approval should remain durable");
        assert_eq!(expired.state, "expired");
        assert_eq!(
            handoff_audits
                .iter()
                .filter(|audit| audit.action == "ai.approval.expired")
                .count(),
            1
        );
        assert!(
            fixture
                .run_service
                .claim_next_approved("approval-racing-worker")
                .await
                .expect("a second approved-wait scan should stay safe")
                .is_none()
        );
        assert!(matches!(
            fixture
                .approval_service
                .consume_approval(
                    requested.lease(),
                    requested.approval_id(),
                    &binding,
                    &preview,
                )
                .await,
            Err(AiError::Conflict)
        ));

        let consumed = fixture
            .approval_service
            .consume_approval(resumed.lease(), requested.approval_id(), &binding, &preview)
            .await
            .expect("exact approved binding should consume once");
        assert_eq!(consumed.approval().approval_id(), requested.approval_id());
        assert_eq!(consumed.lease().state(), crate::AiRunState::Running);
        assert!(matches!(
            fixture
                .approval_service
                .consume_approval(
                    requested.lease(),
                    requested.approval_id(),
                    &binding,
                    &preview,
                )
                .await,
            Err(AiError::Conflict | AiError::Forbidden)
        ));
        let record = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup should succeed")
            .expect("approval should exist");
        assert_eq!(record.state, "consumed");
        assert_eq!(record.consumed_uses, 1);
        assert!(record.consumed_at.is_some());
    }

    /// Exports every AI-owned table through the portable ORM backup runtime.
    async fn export_snapshot(
        database: &Database<SqliteBackend>,
    ) -> (
        graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot,
        std::collections::BTreeMap<String, Vec<graphql_orm::graphql::orm::BackupRow>>,
    ) {
        use graphql_orm::graphql::orm::GraphqlOrmBackupRuntime;
        let entities = crate::AiSchemaModule.entities().to_vec();
        let schema = database.schema_snapshot("ai-approval-test-v1", &entities);
        let mut descriptors = database.list_backup_entities(&entities);
        descriptors
            .sort_by_key(|descriptor| (descriptor.export_order, descriptor.table_name.clone()));
        let mut snapshot = database
            .begin_consistent_snapshot()
            .await
            .expect("backup snapshot should begin");
        let mut rows = std::collections::BTreeMap::new();
        for descriptor in &descriptors {
            let exported = database
                .export_table_rows(&mut snapshot, descriptor)
                .await
                .expect("backup rows should export");
            rows.insert(descriptor.table_name.clone(), exported);
        }
        drop(snapshot);
        (schema, rows)
    }

    /// Restores an exported snapshot into a fresh, migrated, empty target.
    async fn restore_snapshot(
        schema: &graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot,
        rows: &std::collections::BTreeMap<String, Vec<graphql_orm::graphql::orm::BackupRow>>,
    ) -> Database<SqliteBackend> {
        use graphql_orm::graphql::orm::{GraphqlOrmBackupRuntime, RestoreContext};
        let target = migrated_database().await;
        let entities = crate::AiSchemaModule.entities().to_vec();
        let current = target.schema_snapshot("ai-approval-test-v1", &entities);
        let mut restore_source = rows.clone();
        target
            .restore_backup_rows(
                schema,
                &current,
                &mut restore_source,
                &RestoreContext::empty_database(),
            )
            .await
            .expect("snapshot should restore into an empty target");
        target
    }

    async fn approved_wait(
        fixture: &Fixture,
    ) -> (
        AiRunLease,
        AiRequestedApproval,
        AiApprovalBinding,
        AiCanonicalActionPreview,
    ) {
        let (running, tool_call_id) = seed_running_tool(fixture).await;
        let (binding, preview) = approval_binding(fixture, &running, tool_call_id);
        let requested = fixture
            .approval_service
            .request_approval(
                &running,
                binding.clone(),
                preview.clone(),
                fixture.now + Duration::minutes(30),
                true,
            )
            .await
            .expect("approval request should park the run");
        let view = fixture
            .approval_service
            .approval(&fixture.principal, requested.approval_id())
            .await
            .expect("approval read should succeed")
            .expect("approval should be visible");
        fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: view.id,
                    decision: AiApprovalDecision::Approve,
                    expected_version: view.row_version,
                },
            )
            .await
            .expect("approval should be granted");
        (running, requested, binding, preview)
    }

    #[tokio::test]
    async fn restored_snapshot_cannot_reissue_a_consumed_approval() {
        let fingerprint =
            crate::runtime::ai_schema_module_fingerprint().expect("module fingerprint");
        let fixture = fixture().await;
        let recovery = crate::OrmAiRuntimeRecoveryService::new(
            fixture.database.clone(),
            fixture.clock.clone(),
        );
        let gate = crate::AiRuntimeStartGate::new(fingerprint.clone());
        let source_epoch = recovery
            .open_start_gate(&gate)
            .await
            .expect("the source store's live epoch opens its runtime");

        let (running, requested, binding, preview) = approved_wait(&fixture).await;

        // The snapshot is taken while the grant is approved but unconsumed.
        let (schema, rows) = export_snapshot(&fixture.database).await;

        let claim = fixture
            .run_service
            .claim_next_approved("approval-before-restore")
            .await
            .expect("approved wait should be claimable")
            .expect("approved wait should be handed off");
        assert_eq!(claim.lease().recovery_epoch_id(), Some(source_epoch));
        fixture
            .approval_service
            .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
            .await
            .expect("approval should be consumed once before the restore");

        let restored = fixture_on(
            restore_snapshot(&schema, &rows).await,
            true,
            Some(fixture.principal.clone()),
        )
        .await;
        let restored_recovery = crate::OrmAiRuntimeRecoveryService::new(
            restored.database.clone(),
            restored.clock.clone(),
        );
        let restored_gate = crate::AiRuntimeStartGate::new(fingerprint.clone());

        // The restored epoch row is not live, so the gate cannot open and no
        // worker may claim the restored grant or consume it.
        assert!(matches!(
            restored_recovery.open_start_gate(&restored_gate).await,
            Err(AiError::RuntimeNotReady)
        ));
        assert!(!restored_gate.is_ready());
        assert!(matches!(
            restored
                .run_service
                .claim_next_approved("approval-after-restore")
                .await,
            Err(AiError::RuntimeNotReady)
        ));
        assert!(matches!(
            restored.run_service.claim_next("run-after-restore").await,
            Err(AiError::RuntimeNotReady)
        ));
        assert!(
            restored
                .approval_service
                .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
                .await
                .is_err()
        );

        // Closure expires the grant and closes the run under a new
        // generation. The restore-closure epoch is not live.
        let restored_run = AiRunRecord::find_by_id(&restored.database, &running.run_id().0)
            .await
            .expect("restored run lookup")
            .expect("restored run");
        assert_eq!(restored_run.state, "waiting_approval");
        let applied = restored_recovery
            .reconcile_restore(
                &crate::OrmAiRestoreFactCollector::new(restored.database.clone()),
                fingerprint.clone(),
                Some("restore-operator".to_owned()),
            )
            .await
            .expect("restore closure should apply");
        assert!(!applied.is_repeat());
        assert!(applied.plan().plan().fatal_issue_count() > 0);
        assert_eq!(applied.closure().approvals_expired(), 1);
        assert_eq!(applied.closure().runs_recovery_required(), 1);
        assert!(matches!(
            restored_recovery.readiness_proof().await,
            Err(AiError::RuntimeNotReady)
        ));

        let approval = AiApprovalRecord::find_by_id(&restored.database, &requested.approval_id().0)
            .await
            .expect("restored approval lookup")
            .expect("restored approval");
        assert_eq!(approval.state, "expired");
        assert_eq!(approval.consumed_uses, 0);
        let closed_run = AiRunRecord::find_by_id(&restored.database, &running.run_id().0)
            .await
            .expect("closed run lookup")
            .expect("closed run");
        assert_eq!(closed_run.state, "recovery_required");
        assert_eq!(
            closed_run.lease_generation,
            restored_run.lease_generation + 1
        );
        assert!(closed_run.lease_owner.is_none() && closed_run.lease_expires_at.is_none());

        // After review, an operator acknowledgement reopens the restored
        // store. The expired grant and the closed run stay closed.
        let reopened_epoch = restored_recovery
            .acknowledge_reviewed_restore(
                applied.epoch_id(),
                "restore-operator",
                "reviewed restored approvals and closed runs",
            )
            .await
            .expect("the reviewed closure should be acknowledged");
        restored_gate
            .open(&reopened_epoch)
            .expect("the acknowledged epoch opens the restored runtime");
        assert!(
            restored
                .run_service
                .claim_next_approved("approval-after-acknowledgement")
                .await
                .expect("an approved-wait scan should succeed")
                .is_none()
        );
        assert!(
            restored
                .approval_service
                .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
                .await
                .is_err()
        );
        let still_closed = AiRunRecord::find_by_id(&restored.database, &running.run_id().0)
            .await
            .expect("closed run lookup")
            .expect("closed run");
        assert_eq!(still_closed.state, "recovery_required");

        // The source deployment keeps its live epoch across restarts.
        assert_eq!(
            recovery
                .readiness_proof()
                .await
                .expect("the source epoch stays live")
                .epoch_id(),
            source_epoch
        );
    }

    #[tokio::test]
    async fn consumption_refuses_when_the_store_epoch_is_no_longer_live() {
        let fixture = fixture().await;
        let (_, requested, binding, preview) = approved_wait(&fixture).await;
        let claim = fixture
            .run_service
            .claim_next_approved("approval-epoch-worker")
            .await
            .expect("approved wait should be claimable")
            .expect("approved wait should be handed off");

        // Close the store without touching the run, its lease, or the grant:
        // only the in-transaction epoch check can refuse consumption.
        crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
        assert!(matches!(
            fixture
                .approval_service
                .consume_approval(claim.lease(), requested.approval_id(), &binding, &preview)
                .await,
            Err(AiError::RuntimeNotReady)
        ));
    }

    #[tokio::test]
    async fn an_empty_ledger_over_existing_approvals_stays_closed_until_acknowledged() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(30)).await;
        let (running, _) = seed_running_tool(&fixture).await;

        // An empty ledger over existing state: a store upgraded to this
        // release, or restored from a backup taken before its first epoch.
        let epochs = AiRuntimeRecoveryRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("ledger rows");
        for epoch in epochs {
            let id = epoch.id;
            fixture
                .database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        tx.delete_by_id::<AiRuntimeRecoveryRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
                .await
                .expect("ledger row should delete");
        }
        assert!(matches!(
            fixture.run_service.heartbeat(&running).await,
            Err(AiError::RuntimeNotReady)
        ));
        let recovery = crate::OrmAiRuntimeRecoveryService::new(
            fixture.database.clone(),
            fixture.clock.clone(),
        );
        assert!(matches!(
            recovery.readiness_proof().await,
            Err(AiError::RuntimeNotReady)
        ));
        assert!(matches!(
            fixture
                .run_service
                .claim_next_approved("pre-epoch-worker")
                .await,
            Err(AiError::RuntimeNotReady)
        ));

        let applied = recovery
            .reconcile_restore(
                &crate::OrmAiRestoreFactCollector::new(fixture.database.clone()),
                crate::runtime::ai_schema_module_fingerprint().expect("module fingerprint"),
                Some("restore-operator".to_owned()),
            )
            .await
            .expect("restore closure should apply");
        assert_eq!(applied.closure().approvals_expired(), 1);
        assert_eq!(applied.closure().runs_recovery_required(), 2);
        recovery
            .acknowledge_reviewed_restore(applied.epoch_id(), "restore-operator", "reviewed")
            .await
            .expect("the reviewed closure should be acknowledged");
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval lookup")
            .expect("approval");
        assert_eq!(approval.state, "expired");
        assert!(matches!(
            fixture.run_service.heartbeat(&running).await,
            Err(AiError::Conflict)
        ));
    }

    /// A session-bound delegation narrowed to one exact operation for `principal`.
    fn delegated_request_principal(principal: &AuthPrincipal) -> AuthPrincipal {
        let AuthPrincipal::User(mut user) = principal.clone() else {
            unreachable!("approval fixture principal is a user session")
        };
        user.token_claims.grant_kind =
            Some(agql_auth::AccessTokenGrantKind::SessionBoundDelegation);
        user.token_claims.actor = Some(agql_auth::ActorIdentity {
            sub: "ai-coordinator".to_owned(),
            amr: vec!["service".to_owned()],
        });
        user.token_claims.resource_type = Some("graphql_operation".to_owned());
        user.token_claims.resource_id = Some("records_count".to_owned());
        user.token_claims.operation = Some(agql_auth::ExactOperationBinding::new(
            "RecordsCount",
            "sha256:reviewed-document",
        ));
        AuthPrincipal::User(user)
    }

    /// A sessionless access-token grant for the same user.
    fn sessionless_request_principal(principal: &AuthPrincipal) -> AuthPrincipal {
        let AuthPrincipal::User(mut user) = principal.clone() else {
            unreachable!("approval fixture principal is a user session")
        };
        user.token_claims.grant_kind = Some(agql_auth::AccessTokenGrantKind::Sessionless);
        AuthPrincipal::User(user)
    }

    #[tokio::test]
    async fn delegated_request_principal_cannot_decide_an_approval() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(10)).await;
        let id = requested.approval_id();
        let view = fixture
            .approval_service
            .approval(&fixture.principal, id)
            .await
            .unwrap()
            .unwrap();
        for refused in [
            delegated_request_principal(&fixture.principal),
            sessionless_request_principal(&fixture.principal),
        ] {
            for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
                let error = fixture
                    .approval_service
                    .decide_approval(
                        &refused,
                        DecideAiApprovalInput {
                            id: id.0,
                            decision,
                            expected_version: view.row_version,
                        },
                    )
                    .await
                    .expect_err("a delegated or sessionless credential must not decide");
                assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
            }
        }
        let record = AiApprovalRecord::find_by_id(&fixture.database, &id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.state, "pending");
        assert_eq!(record.row_version, view.row_version);
    }

    #[tokio::test]
    async fn delegated_request_principal_cannot_revoke_an_approval() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(10)).await;
        let id = requested.approval_id();
        let view = fixture
            .approval_service
            .approval(&fixture.principal, id)
            .await
            .unwrap()
            .unwrap();
        let approved = fixture
            .approval_service
            .decide_approval(
                &fixture.principal,
                DecideAiApprovalInput {
                    id: id.0,
                    decision: AiApprovalDecision::Approve,
                    expected_version: view.row_version,
                },
            )
            .await
            .expect("the session owner should approve");
        for refused in [
            delegated_request_principal(&fixture.principal),
            sessionless_request_principal(&fixture.principal),
        ] {
            let error = fixture
                .approval_service
                .revoke_approval(
                    &refused,
                    RevokeAiApprovalInput {
                        id: id.0,
                        expected_version: approved.row_version,
                    },
                )
                .await
                .expect_err("a delegated or sessionless credential must not revoke");
            assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
        }
        let record = AiApprovalRecord::find_by_id(&fixture.database, &id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.state, "approved");
        assert_eq!(record.row_version, approved.row_version);
    }

    #[tokio::test]
    async fn delegated_request_principal_cannot_read_approvals() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(10)).await;
        let id = requested.approval_id();
        let session_id = requested.lease().session_id();
        let page = || {
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(10, 20)
            .unwrap()
        };
        assert_eq!(
            fixture
                .approval_service
                .approvals(&fixture.principal, session_id, page())
                .await
                .unwrap()
                .edges
                .len(),
            1
        );
        for refused in [
            delegated_request_principal(&fixture.principal),
            sessionless_request_principal(&fixture.principal),
        ] {
            let error = fixture
                .approval_service
                .approval(&refused, id)
                .await
                .expect_err("a delegated or sessionless credential must not read a preview");
            assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
            let error = fixture
                .approval_service
                .approvals(&refused, session_id, page())
                .await
                .expect_err("a delegated or sessionless credential must not list approvals");
            assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
        }
    }

    /// Returns the fixture principal with a different tenant claim.
    fn other_tenant_principal(principal: &AuthPrincipal) -> AuthPrincipal {
        let AuthPrincipal::User(mut user) = principal.clone() else {
            unreachable!("approval fixture principal is a user session")
        };
        user.token_claims.tenant_id = Some("tenant-other".to_owned());
        AuthPrincipal::User(user)
    }

    #[tokio::test]
    async fn approvals_are_confined_to_the_principal_tenant_claim() {
        let fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::minutes(10)).await;
        let id = requested.approval_id();
        let session_id = requested.lease().session_id();
        let view = fixture
            .approval_service
            .approval(&fixture.principal, id)
            .await
            .unwrap()
            .expect("the same-tenant principal reads the approval");
        // The host access policy allows everything; only the crate-level
        // tenant predicate separates the two principals.
        let other = fixture_on(
            fixture.database.clone(),
            true,
            Some(other_tenant_principal(&fixture.principal)),
        )
        .await;
        let page = KeysetConnectionInput {
            first: Some(10),
            ..Default::default()
        }
        .validate(10, 20)
        .unwrap();
        assert!(
            other
                .approval_service
                .approval(&other.principal, id)
                .await
                .unwrap()
                .is_none()
        );
        let error = other
            .approval_service
            .approvals(&other.principal, session_id, page)
            .await
            .expect_err("another tenant must not list approvals");
        assert!(matches!(error, AiError::NotFound), "{error:?}");
        for decision in [AiApprovalDecision::Approve, AiApprovalDecision::Deny] {
            let error = other
                .approval_service
                .decide_approval(
                    &other.principal,
                    DecideAiApprovalInput {
                        id: id.0,
                        decision,
                        expected_version: view.row_version,
                    },
                )
                .await
                .expect_err("another tenant must not decide");
            assert!(matches!(error, AiError::NotFound), "{error:?}");
        }
        let record = AiApprovalRecord::find_by_id(&fixture.database, &id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.state, "pending");
        assert_eq!(record.row_version, view.row_version);
    }

    /// Rewrites a parked wait as a pre-0.130.0 release would have stored it
    /// for a delegated or sessionless credential: the run and its approval are
    /// bound to that credential's reference.
    async fn store_legacy_delegated_wait(
        fixture: &Fixture,
        run_id: AiRunId,
        approval_id: AiApprovalId,
        reference: &PrincipalReference,
    ) {
        let encoded = serde_json::to_value(reference).unwrap();
        let fingerprint = AiApprovalBinding::principal_fingerprint(reference);
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.update_by_id::<AiRunRecord>(
                        &run_id.0,
                        UpdateAiRunRecordInput {
                            principal_reference: Some(encoded),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.update_by_id::<AiApprovalRecord>(
                        &approval_id.0,
                        UpdateAiApprovalRecordInput {
                            principal_reference_fingerprint: Some(fingerprint),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .unwrap();
    }

    async fn assert_delegated_wait_closed(
        fixture: &Fixture,
        kind: &str,
        run_id: AiRunId,
        approval_id: AiApprovalId,
        tool_call_id: Uuid,
    ) {
        let code = crate::principal_projection::DELEGATED_REFERENCE_CODE;
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "cancelled", "{kind}");
        assert_eq!(run.error_code.as_deref(), Some(code), "{kind}");
        assert!(run.lease_owner.is_none() && run.lease_expires_at.is_none());
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approval.state, "expired", "{kind}");
        assert_eq!(approval.consumed_uses, 0, "{kind} approval never consumed");
        assert!(approval.consumed_at.is_none());
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "approval_expired", "{kind}");
        assert!(call.protected_result.is_none(), "{kind} tool never ran");
        let events = fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionEventRecord>()
                        .filter(AiSessionEventRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(run.session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .unwrap();
        // No content-protection policy is resolved for the delegated wait,
        // so only the content-free canonical terminal event is written.
        assert!(
            !events
                .iter()
                .any(|event| event.event_type == "approval_wait_reconciled"),
            "{kind}"
        );
        let terminal = events
            .iter()
            .find(|event| event.event_type == "run_cancelled")
            .expect("canonical terminal event");
        let metadata = crate::orm_runs::open_terminal_event_metadata(
            &terminal.event_type,
            &terminal.protected_payload,
        )
        .unwrap()
        .unwrap();
        assert_eq!(metadata["failure"]["code"], code, "{kind}");
        assert_eq!(metadata["failure"]["retryable"], false, "{kind}");
        assert!(
            fixture
                .run_service
                .claim_next_approved("delegated-resume-probe")
                .await
                .unwrap()
                .is_none()
        );
    }

    struct UnreachableResolution;
    #[async_trait]
    impl CurrentPrincipalResolver for UnreachableResolution {
        async fn resolve(
            &self,
            _: &PrincipalReference,
        ) -> agql_auth::AuthResult<ResolvedPrincipal> {
            panic!("legacy references must not reach the host resolver")
        }
    }
    struct UnreachableProtection;
    #[async_trait]
    impl AiContentProtectionPolicyResolver for UnreachableProtection {
        async fn resolve(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
        ) -> Result<AiContentProtectionPolicy, AiError> {
            panic!("legacy references must not reach the protection policy")
        }
    }

    #[tokio::test]
    async fn delegated_consumed_wait_requires_recovery_without_host_callbacks() {
        let mut fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        let reference =
            crate::principal_projection::test_delegated_references(&fixture.principal.reference())
                .pop()
                .unwrap()
                .1;
        store_legacy_delegated_wait(
            &fixture,
            requested.lease().run_id(),
            requested.approval_id(),
            &reference,
        )
        .await;
        AiApprovalRecord::update_by_id(
            &fixture.database,
            &requested.approval_id().0,
            UpdateAiApprovalRecordInput {
                state: Some("consumed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        fixture.reconciliation_service.principal_resolver =
            (Arc::new(UnreachableResolution) as Arc<dyn CurrentPrincipalResolver>).into();
        fixture.reconciliation_service.protection_policy = Arc::new(UnreachableProtection);
        let report = fixture
            .reconciliation_service
            .reconcile_waits("legacy-malformed")
            .await
            .unwrap();
        assert_eq!(report.recovery_required, 1);
        let run = AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "recovery_required");
    }

    #[tokio::test]
    async fn legacy_delegated_approved_wait_is_never_resumed() {
        let base = fixture().await.principal.reference();
        for (kind, reference) in crate::principal_projection::test_delegated_references(&base) {
            let mut fixture = fixture().await;
            let (_, requested, _, _) = approved_wait(&fixture).await;
            let run_id = requested.lease().run_id();
            let approval_id = requested.approval_id();
            let tool_call = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
                .await
                .unwrap()
                .unwrap()
                .tool_call_id;
            store_legacy_delegated_wait(&fixture, run_id, approval_id, &reference).await;

            assert!(
                fixture
                    .run_service
                    .claim_next_approved("delegated-resume-worker")
                    .await
                    .expect("the claim pass stays safe")
                    .is_none(),
                "{kind} must not be handed to a worker"
            );
            let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id.0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(approval.state, "expired", "{kind}");
            let run = AiRunRecord::find_by_id(&fixture.database, &run_id.0)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(run.state, "waiting_approval", "{kind}");

            fixture.reconciliation_service.principal_resolver =
                (Arc::new(UnreachableResolution) as Arc<dyn CurrentPrincipalResolver>).into();
            fixture.reconciliation_service.protection_policy = Arc::new(UnreachableProtection);
            let report = fixture
                .reconciliation_service
                .reconcile_waits("delegated-wait-reconciler")
                .await
                .expect("reconciliation closes the delegated wait");
            assert_eq!(report.cancelled_delegated, 1, "{kind}: {report:?}");
            assert_eq!(report.still_waiting, 0, "{kind}: {report:?}");
            assert_delegated_wait_closed(&fixture, kind, run_id, approval_id, tool_call).await;
        }
    }

    #[tokio::test]
    async fn legacy_delegated_pending_wait_is_closed_without_resolution() {
        let base = fixture().await.principal.reference();
        for (kind, reference) in crate::principal_projection::test_delegated_references(&base) {
            // The wait policy would keep a current wait parked; it is never
            // consulted for a delegated reference.
            let fixture = fixture_with_wait_policy(true).await;
            let (requested, tool_call_id) =
                request_wait(&fixture, fixture.now + Duration::hours(2)).await;
            let run_id = requested.lease().run_id();
            let approval_id = requested.approval_id();
            store_legacy_delegated_wait(&fixture, run_id, approval_id, &reference).await;
            let report = fixture
                .reconciliation_service
                .reconcile_waits("delegated-wait-reconciler")
                .await
                .expect("reconciliation closes the delegated wait");
            assert_eq!(report.cancelled_delegated, 1, "{kind}: {report:?}");
            assert_eq!(report.still_waiting, 0, "{kind}: {report:?}");
            assert_delegated_wait_closed(&fixture, kind, run_id, approval_id, tool_call_id.0).await;
        }
    }

    struct AllowTriageAccess;

    #[async_trait]
    impl crate::AiAccessPolicy for AllowTriageAccess {
        async fn can_access_scope(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: crate::AiSessionAction,
        ) -> crate::AiAccessDecision {
            crate::AiAccessDecision::allow("approval-triage-test", "v1")
        }

        async fn can_access_session(
            &self,
            _: &AuthPrincipal,
            _: AiSessionId,
            _: crate::AiSessionAction,
        ) -> crate::AiAccessDecision {
            crate::AiAccessDecision::allow("approval-triage-test", "v1")
        }
    }

    #[tokio::test]
    async fn triage_pending_turn_end_unsettles_when_real_approval_is_requested_and_refuses_settle()
    {
        use crate::{AiSessionSettledOverride, AiSessionTriageService, SettleAiSessionInput};

        let fixture = fixture().await;
        let (lease, tool_call_id) = seed_running_tool(&fixture).await;
        let session_id = lease.session_id();
        let triage = crate::OrmAiSessionTriageService::new(
            fixture.database.clone(),
            Arc::new(AllowTriageAccess),
            fixture.clock.clone(),
        );

        let pending = triage
            .settle_session(
                &fixture.principal,
                SettleAiSessionInput {
                    session_id: session_id.0,
                },
            )
            .await
            .expect("active running session should record PendingTurnEnd");
        assert!(!pending.settled);
        assert_eq!(
            pending.settled_override,
            Some(AiSessionSettledOverride::PendingTurnEnd)
        );

        // Trigger the real approval request path (OrmAiApprovalService::request_approval ->
        // OrmAiRunService::request_approval_inner -> on_pending_approval).
        let (binding, preview) = approval_binding(&fixture, &lease, tool_call_id);
        let expiry = fixture.now + Duration::minutes(10);
        let requested = fixture
            .approval_service
            .request_approval(&lease, binding, preview, expiry, false)
            .await
            .expect("real approval request should succeed with triage row present");
        assert_eq!(requested.lease().run_id(), lease.run_id());

        let run = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
            .await
            .expect("run lookup")
            .expect("run should exist");
        assert_eq!(run.state, crate::AiRunState::WaitingApproval.as_str());

        let after_approval = triage
            .session_triage(&fixture.principal, session_id)
            .await
            .expect("triage read should succeed")
            .expect("session should remain visible");
        assert!(!after_approval.settled);
        assert_eq!(after_approval.settled_at, None);
        assert_eq!(
            after_approval.settled_override,
            Some(AiSessionSettledOverride::Unsettled)
        );
        assert!(after_approval.unsettled_at.is_some());

        // Settling while waiting on a real approval must be refused with Conflict.
        let refused = triage
            .settle_session(
                &fixture.principal,
                SettleAiSessionInput {
                    session_id: session_id.0,
                },
            )
            .await
            .expect_err("waiting_approval session must refuse settle");
        assert!(matches!(refused, AiError::Conflict));

        // Verify the inbox recorded the pending_approval auto-unsettle event.
        let events = AiInboxEventRecord::query(fixture.database.pool())
            .filter(AiInboxEventRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session_id.0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(20)
            .fetch_all()
            .await
            .expect("inbox events should load");
        assert!(events.iter().any(|event| {
            event.event_type == crate::orm_session_triage::SESSION_TRIAGE_CHANGED_EVENT
                && event.protected_payload.as_ref().is_some_and(|payload| {
                    payload["value"]["action"] == "unsettled"
                        && payload["value"]["reason"] == "pending_approval"
                })
        }));
    }

    #[tokio::test]
    async fn batched_approval_listing_preserves_high_impact_mfa_and_expiry_views() {
        let fixture = fixture().await;
        let (lease, tool_call_id) = seed_running_tool(&fixture).await;
        let session_id = lease.session_id();
        let (binding, preview) = approval_binding(&fixture, &lease, tool_call_id);
        let expiry = fixture.now + Duration::minutes(10);
        let requested = fixture
            .approval_service
            .request_approval(&lease, binding, preview, expiry, false)
            .await
            .expect("approval request should succeed");
        let approval_id = requested.approval_id();

        // Mark the tool call high_impact even though the staged approval row
        // recorded `recent_mfa_required = false`, verifying batched listing
        // reflects the live tool call risk identically to single-row `approval`.
        AiToolCallRecord::update_by_id(
            &fixture.database,
            &tool_call_id.0,
            UpdateAiToolCallRecordInput {
                risk: Some(HIGH_IMPACT_RISK.to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("high_impact update");

        let page = KeysetConnectionInput {
            first: Some(10),
            after: None,
            last: None,
            before: None,
            include_total_count: false,
        }
        .validate(10, 20)
        .expect("valid page");
        let connection = fixture
            .approval_service
            .approvals(&fixture.principal, session_id, page.clone())
            .await
            .expect("batched approvals listing should succeed");
        assert_eq!(connection.edges.len(), 1);
        assert_eq!(connection.edges[0].node.id, approval_id.0);
        assert_eq!(connection.edges[0].node.state, "pending");
        assert!(connection.edges[0].node.recent_mfa_required);

        // Advancing past expiry reports the view as expired identically.
        fixture.clock.advance_seconds(11 * 60);
        let expired_connection = fixture
            .approval_service
            .approvals(&fixture.principal, session_id, page)
            .await
            .expect("expired batched listing should succeed");
        assert_eq!(expired_connection.edges.len(), 1);
        assert_eq!(expired_connection.edges[0].node.state, "expired");
    }

    #[tokio::test]
    async fn view_in_authorized_session_rejects_cross_session_record() {
        let fixture = fixture().await;
        let (lease, tool_call_id) = seed_running_tool(&fixture).await;
        let (binding, preview) = approval_binding(&fixture, &lease, tool_call_id);
        let expiry = fixture.now + Duration::minutes(10);
        let requested = fixture
            .approval_service
            .request_approval(&lease, binding, preview, expiry, false)
            .await
            .expect("approval request should succeed");
        let record = AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
            .await
            .expect("approval query")
            .expect("approval row");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .expect("call query")
            .expect("call row");
        let run = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
            .await
            .expect("run query")
            .expect("run row");
        let calls_by_id = HashMap::from([(call.id, call)]);
        let runs_by_id = HashMap::from([(run.id, run)]);
        let policy = fixture
            .approval_service
            .protection_policy(&fixture.principal, &fixture.scope)
            .await
            .expect("content protection policy");

        let other_session_id = AiSessionId::new();
        assert_ne!(other_session_id.0, record.session_id);
        let error = fixture
            .approval_service
            .view_in_authorized_session(
                &fixture.principal,
                other_session_id,
                &fixture.scope,
                &policy,
                &record,
                &calls_by_id,
                &runs_by_id,
            )
            .await
            .expect_err("cross-session approval record must be rejected");
        assert!(matches!(error, AiError::Forbidden));
    }
}
