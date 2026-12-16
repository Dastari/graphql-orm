//! Shared fixtures of the durable subscription-wait tests.

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, Clock, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use futures::stream;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    GraphqlSubscriptionConditionField, GraphqlSubscriptionConditionOperator,
    GraphqlSubscriptionObservationDescriptor, GraphqlSubscriptionReplayMode, OrmSchemaModule,
    TransactionMode,
};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::coordinator_checkpoint_hash;
use crate::orm_support::principal_identity;
use crate::persistence::{
    AiAuditEventRecord, AiAuditEventRecordWhereInput, AiBudgetReservationRecord,
    AiInboxStreamRecord, AiInboxStreamRecordWhereInput, AiRunRecord, AiRunRecordWhereInput,
    AiSessionRecord, AiSubscriptionWaiterRecord, CreateAiBudgetReservationRecordInput,
    CreateAiRunRecordInput, CreateAiSessionRecordInput, UpdateAiInboxStreamRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{
    AiAgentRuleResolution, AiContentProtectionPolicy, AiEgressDecisionAudit, AiEgressManifest,
    AiError, AiGraphqlSubscriptionCondition, AiOrmBackend, AiProviderCallResult,
    AiReplayableSubscriptionEvent, AiReplayableSubscriptionOpenRequest,
    AiReplayableSubscriptionSourceItem, AiReplayableSubscriptionSourceRegistry,
    AiRulePolicyService, AiRuleRunUsage, AiRunLease, AiRunState, AiScope, AiSessionAction,
    AiSessionId, AiSubscriptionReplayPosition, AiToolDescriptor, AiToolId, AiToolResultEgressRoute,
    DataClassification, OrmAiRunService, ToolGraphqlRequest, ToolMaturity,
};

use super::conditions::condition_matches;
use super::service::OrmAiSubscriptionWaitService;
use super::support::source_state_is_invalid;
use super::types::{
    AiRegisteredSubscriptionWait, AiSubscriptionWaitLimits, AiSubscriptionWaitRegistrationContext,
};

#[cfg(feature = "sqlite")]
use super::adapters::{AiSubscriptionCheckpointAdopter, AiSupervisedSubscriptionCheckpointControl};
#[cfg(feature = "sqlite")]
use super::support::waiter_exact_state;
#[cfg(feature = "sqlite")]
use super::types::AiSubscriptionWaitWorkerOutcome;
#[cfg(feature = "sqlite")]
use crate::orm_tools::canonical_json_hash;
#[cfg(feature = "sqlite")]
use crate::persistence::{
    AiInboxEventRecord, AiInboxEventRecordWhereInput, AiRetentionPolicyRecord,
    AiRunAttemptOutcomeRecord, AiRunAttemptOutcomeRecordWhereInput, AiRunStepRecord,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput, AiToolCallRecord,
    CreateAiRetentionPolicyRecordInput, UpdateAiSessionRecordInput,
    UpdateAiSubscriptionWaiterRecordInput, UpdateAiToolCallRecordInput,
};
#[cfg(feature = "sqlite")]
use crate::{AiProviderSessionBindingRecord, AiSessionRetentionService, ai_scope_key};
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::filters::UuidFilter;
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::ApplyOptions;

#[cfg(feature = "sqlite")]
mod brokered;
mod brokered_support;
mod claim_candidates;
#[cfg(feature = "sqlite")]
mod claim_rotation;
mod conditions;
mod failure_audits;
mod hidden_rows;
mod leftovers;
#[cfg(feature = "sqlite")]
mod lifecycle;
mod quarantine;
mod repair;
mod temporary_failures;
mod waiter_schema_upgrade;

#[cfg(feature = "sqlite")]
pub(crate) use brokered::BrokeredReplayFixture;

const TEST_NOW: i64 = 1_900_000_000;

/// What the fixture's identity service answers: the principal while `active`,
/// otherwise a refusal, and no answer at all during an outage.
struct TestIdentity {
    active: AtomicBool,
    /// Answers left before the outage begins, if one does.
    answers: std::sync::Mutex<Option<usize>>,
    /// What content protection answers instead of working, if anything.
    protection: std::sync::Mutex<Option<ProtectionFault>>,
}

#[derive(Clone, Copy, Debug)]
enum ProtectionFault {
    /// Stored content cannot be opened for this reason.
    Open(crate::ContentProtectionError),
    /// The policy is one for another scope.
    OtherScope,
    /// The policy is not ready.
    NotReady,
}

impl TestIdentity {
    fn store(&self, active: bool, ordering: Ordering) {
        self.active.store(active, ordering);
    }

    fn set_outage(&self, outage: bool) {
        *self.answers.lock().unwrap() = outage.then_some(0);
    }

    fn set_protection(&self, fault: Option<ProtectionFault>) {
        *self.protection.lock().unwrap() = fault;
    }

    /// Starts an outage after `answers` more resolutions.
    fn set_outage_after(&self, answers: usize) {
        *self.answers.lock().unwrap() = Some(answers);
    }

    fn unavailable(&self) -> bool {
        match self.answers.lock().unwrap().as_mut() {
            None => false,
            Some(0) => true,
            Some(answers) => {
                *answers -= 1;
                false
            }
        }
    }
}

struct TestPrincipalResolver {
    principal: AuthPrincipal,
    active: Arc<TestIdentity>,
    clock: Arc<FixedClock>,
}

#[async_trait]
impl CurrentPrincipalResolver for TestPrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        if self.active.unavailable() {
            return Err(agql_auth::AuthError::AuthServiceUnavailable);
        }
        if !self.active.active.load(Ordering::SeqCst) {
            return Err(agql_auth::AuthError::Forbidden);
        }
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
    }
}

struct TestAccess(Arc<AtomicBool>);

#[async_trait]
impl crate::AiAccessPolicy for TestAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> crate::AiAccessDecision {
        if self.0.load(Ordering::SeqCst) {
            crate::AiAccessDecision::allow("subscription-wait-test", "v1")
        } else {
            crate::AiAccessDecision::deny("revoked", "v1")
        }
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> crate::AiAccessDecision {
        if self.0.load(Ordering::SeqCst) {
            crate::AiAccessDecision::allow("subscription-wait-test", "v1")
        } else {
            crate::AiAccessDecision::deny("revoked", "v1")
        }
    }
}

struct TestContextFactory;

#[async_trait]
impl crate::GraphqlRequestContextFactory for TestContextFactory {
    async fn build(
        &self,
        _principal: &ResolvedPrincipal,
        _target: &crate::GraphqlExecutionTarget,
        _request: &ToolGraphqlRequest,
    ) -> Result<crate::GraphqlRequestContext, crate::ToolExecutionError> {
        Ok(crate::GraphqlRequestContext::new(()))
    }
}

struct TestGraphqlExecutor;

#[async_trait]
impl crate::AuthenticatedGraphqlExecutor for TestGraphqlExecutor {
    async fn execute(
        &self,
        _context: crate::GraphqlRequestContext,
        _request: ToolGraphqlRequest,
    ) -> Result<crate::ToolGraphqlResponse, crate::ToolExecutionError> {
        Err(crate::ToolExecutionError::Execution)
    }
}

struct TestToolPolicy;

#[async_trait]
impl crate::AiToolAuthorizationPolicy for TestToolPolicy {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        _variables: &Value,
    ) -> crate::AiToolAuthorizationDecision {
        crate::AiToolAuthorizationDecision::allow(
            "subscription-wait-test",
            "tool-policy-v1",
            format!("auth:{}", principal.principal().subject()),
        )
    }
}

struct TestEgress;

#[async_trait]
impl crate::AiEgressPolicy for TestEgress {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        manifest: &AiEgressManifest,
    ) -> crate::AiEgressDecision {
        crate::AiEgressDecision::allow(
            manifest,
            "subscription-egress-v1",
            principal.principal().subject(),
        )
    }
}

struct TestEgressAudit;

#[async_trait]
impl AiEgressDecisionAudit for TestEgressAudit {
    async fn record(
        &self,
        _manifest: &AiEgressManifest,
        _decision: &crate::AiEgressDecision,
    ) -> Result<(), AiError> {
        Ok(())
    }
}

#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
struct TestProviderSessions {
    database: Database<AiOrmBackend>,
    parks: AtomicUsize,
    confirmations: AtomicUsize,
    cleanup_requests: AtomicUsize,
    invalidate_registration_after_park: AtomicBool,
}

#[cfg(feature = "sqlite")]
struct EmptySupervisedCheckpointControl;

#[cfg(feature = "sqlite")]
#[async_trait]
impl crate::AiAgentSupervisedCheckpointControl for EmptySupervisedCheckpointControl {
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

    async fn adopt(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedSupervisedToolBatch>, AiError> {
        Ok(None)
    }

    async fn consume(
        &self,
        _lease: &AiRunLease,
        _adopted: &crate::AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }
}

#[async_trait]
impl crate::AiProviderSessionService for TestProviderSessions {
    async fn inspect_for_run(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiProviderSessionBindingView>, AiError> {
        Ok(None)
    }

    async fn bind_for_run(
        &self,
        _lease: &AiRunLease,
        _request: crate::AiProviderSessionBindRequest,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    async fn claim_for_run(
        &self,
        _lease: &AiRunLease,
        _expected: &crate::AiProviderSessionDescriptor,
        _expected_transcript_fingerprint: &str,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    async fn open_for_run(
        &self,
        _lease: &AiRunLease,
        _claim: &crate::AiProviderSessionClaim,
    ) -> Result<crate::AiOpenedProviderSession, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    async fn heartbeat(
        &self,
        _lease: &AiRunLease,
        _claim: &crate::AiProviderSessionClaim,
    ) -> Result<crate::AiProviderSessionClaim, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    async fn park_for_wait(
        &self,
        _lease: &AiRunLease,
        request: crate::AiProviderSessionWaitParkRequest,
    ) -> Result<crate::AiProviderSessionParkedWait, AiError> {
        self.parks.fetch_add(1, Ordering::SeqCst);
        if self
            .invalidate_registration_after_park
            .swap(false, Ordering::SeqCst)
        {
            AiRunRecord::update_by_id(
                &self.database,
                &request.claim.run_id.0,
                UpdateAiRunRecordInput {
                    state: Some(AiRunState::Failed.as_str().to_owned()),
                    error_code: Some(Some("test_registration_race".to_owned())),
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| AiError::PersistenceFailed)?;
        }
        Ok(crate::AiProviderSessionParkedWait {
            binding_id: request.claim.binding_id,
            session_id: request.claim.session_id,
            source_run_id: request.claim.run_id,
            source_attempt_id: request.claim.attempt_id,
            source_run_lease_generation: request.claim.run_lease_generation,
            source_binding_claim_generation: request.claim.binding_claim_generation,
            park_generation: 1,
            wait: request.wait,
            source_checkpoint_id: request.source_checkpoint_id,
            source_checkpoint_fingerprint: request.source_checkpoint_fingerprint,
            continuation_fingerprint: request.continuation_fingerprint,
            binding_row_version: request.claim.binding_row_version + 1,
        })
    }

    async fn confirm_parked_wait(
        &self,
        _parked: &crate::AiProviderSessionParkedWait,
    ) -> Result<(), AiError> {
        self.confirmations.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn require_parked_wait_cleanup(
        &self,
        _parked: &crate::AiProviderSessionParkedWait,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        self.cleanup_requests.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn require_wait_handoff_cleanup(
        &self,
        _request: &crate::AiProviderSessionWaitParkRequest,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        self.cleanup_requests.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn commit_turn(
        &self,
        _lease: &AiRunLease,
        _claim: &crate::AiProviderSessionClaim,
        _commit: crate::AiProviderSessionCommit,
    ) -> Result<crate::AiProviderSessionBindingView, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    async fn require_cleanup(
        &self,
        _claim: &crate::AiProviderSessionClaim,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Ok(())
    }

    async fn claim_cleanup(
        &self,
        _worker_id: &str,
    ) -> Result<Option<crate::AiProviderSessionCleanupClaim>, AiError> {
        Ok(None)
    }

    async fn open_for_cleanup(
        &self,
        _claim: &crate::AiProviderSessionCleanupClaim,
        _policy: &AiContentProtectionPolicy,
    ) -> Result<crate::AiProviderSessionDeletionRequest, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    async fn complete_cleanup(
        &self,
        _claim: &crate::AiProviderSessionCleanupClaim,
        _proof: crate::AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    async fn schedule_cleanup_retry(
        &self,
        _claim: &crate::AiProviderSessionCleanupClaim,
        _delay: Duration,
        _reason_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }
}

struct TestProtection;

#[async_trait]
impl crate::AiContentProtectionPolicyResolver for TestProtection {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: crate::AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

/// [`TestProtection`] with the faults of the fixture's [`TestIdentity`].
struct FaultyProtection(Arc<TestIdentity>);

#[async_trait]
impl crate::AiContentProtectionPolicyResolver for FaultyProtection {
    async fn resolve(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let mut policy = TestProtection.resolve(principal, scope).await?;
        match *self.0.protection.lock().unwrap() {
            Some(ProtectionFault::OtherScope) => policy.scope.id.push_str("-other"),
            Some(ProtectionFault::NotReady) => policy.ready = false,
            Some(ProtectionFault::Open(_)) | None => {}
        }
        Ok(policy)
    }
}

#[async_trait]
impl crate::AiContentProtector for FaultyProtection {
    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &crate::ContentProtectionContext,
        value: Value,
    ) -> Result<crate::ProtectedContentEnvelope, crate::ContentProtectionError> {
        crate::DatabaseManagedContentProtector
            .protect(policy, context, value)
            .await
    }

    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &crate::ContentProtectionContext,
        envelope: &crate::ProtectedContentEnvelope,
    ) -> Result<Value, crate::ContentProtectionError> {
        if let Some(ProtectionFault::Open(error)) = *self.0.protection.lock().unwrap() {
            return Err(error);
        }
        crate::DatabaseManagedContentProtector
            .open(policy, context, envelope)
            .await
    }
}

struct TestRules(crate::AiResolvedRuleSet);

#[async_trait]
impl AiRulePolicyService for TestRules {
    async fn policy(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
    ) -> Result<Option<crate::AiRulePolicyView>, AiError> {
        Ok(None)
    }

    async fn set_policy(
        &self,
        _principal: &AuthPrincipal,
        _input: crate::SetAiRulePolicyInput,
    ) -> Result<crate::AiRulePolicyView, AiError> {
        Err(AiError::Forbidden)
    }

    async fn resolve_for_run(
        &self,
        _principal: &AuthPrincipal,
        target_scope: AiScope,
    ) -> Result<crate::AiResolvedRuleSet, AiError> {
        if target_scope != *self.0.target_scope() {
            return Err(AiError::Forbidden);
        }
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct TestReplaySource {
    items: Arc<
        Mutex<
            VecDeque<Result<AiReplayableSubscriptionSourceItem, crate::AiSubscriptionSourceError>>,
        >,
    >,
    opened_positions: Arc<Mutex<Vec<String>>>,
    captured_requests: Arc<Mutex<Vec<ToolGraphqlRequest>>>,
    /// Runs whenever a worker opens the source.
    on_open: Arc<Mutex<Option<OpenHook>>>,
    /// While set and true, the source cannot authorize an event.
    unavailable: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    /// While true, the source never finishes the authorization of an event.
    stalled: Arc<AtomicBool>,
}

type OpenHook = Arc<dyn Fn() + Send + Sync>;

#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
impl TestReplaySource {
    fn push(&self, item: AiReplayableSubscriptionSourceItem) {
        self.items
            .lock()
            .expect("source queue lock")
            .push_back(Ok(item));
    }
}

#[async_trait]
impl crate::AiReplayableSubscriptionSource for TestReplaySource {
    async fn capture_position(
        &self,
        _principal: &ResolvedPrincipal,
        request: &ToolGraphqlRequest,
    ) -> Result<AiSubscriptionReplayPosition, crate::AiSubscriptionSourceError> {
        self.captured_requests
            .lock()
            .expect("captured requests lock")
            .push(request.clone());
        AiSubscriptionReplayPosition::new(json!({"sequence": 0}), json!({"head": 0}))
    }

    async fn open(
        &self,
        _principal: &ResolvedPrincipal,
        request: AiReplayableSubscriptionOpenRequest,
    ) -> Result<crate::AiReplayableSubscriptionStream, crate::AiSubscriptionSourceError> {
        self.opened_positions
            .lock()
            .expect("opened positions lock")
            .push(request.position().fingerprint().to_owned());
        let hook = self.on_open.lock().expect("open hook lock").clone();
        if let Some(hook) = hook {
            hook();
        }
        let item = self.items.lock().expect("source queue lock").pop_front();
        Ok(Box::pin(stream::iter(item)))
    }

    async fn authorize_event(
        &self,
        _principal: &ResolvedPrincipal,
        _request: &ToolGraphqlRequest,
        event: &AiReplayableSubscriptionEvent,
    ) -> Result<crate::ToolGraphqlResponse, crate::AiSubscriptionSourceError> {
        if self
            .unavailable
            .lock()
            .expect("unavailable lock")
            .as_ref()
            .is_some_and(|failing| failing.load(Ordering::SeqCst))
        {
            return Err(crate::AiSubscriptionSourceError::Unavailable);
        }
        if self.stalled.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        Ok(crate::ToolGraphqlResponse {
            data: event.data().clone(),
            error_codes: Vec::new(),
            application_audit_ref: Some("subscription-source-test".to_owned()),
        })
    }
}

fn test_principal() -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new("subscription-owner".to_owned(), Uuid::from_u128(61))
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-subscription".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

fn test_semantics() -> GraphqlSemanticCatalog {
    let scalar = |name: &str| GraphqlSemanticFieldMetadata {
        field_name: name.to_owned(),
        description: format!("Reviewed public {name}."),
        type_ref: GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: true,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Parent".to_owned(),
        description: "One reviewed parent event.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("id"), scalar("name")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Subscription,
        "ParentChanged",
        "Observe reviewed parent changes.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "id".to_owned(),
            description: "Optional parent identity.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, true),
        }],
        GraphqlSemanticTypeRef::named("Parent", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("subscription operation semantics")
    .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
        replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
        maximum_duration_seconds: Some(120),
        maximum_events: Some(20),
        condition_fields: vec![GraphqlSubscriptionConditionField {
            field_name: "id".to_owned(),
            operators: vec![GraphqlSubscriptionConditionOperator::Equal],
        }],
    })
    .expect("replayable subscription semantics");
    GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("subscription semantic catalog")
}

fn test_rules(scope: AiScope) -> crate::AiResolvedRuleSet {
    crate::AiResolvedRuleSet::new(
        scope,
        crate::AiRuleConstraints {
            enabled: true,
            maximum_classification: DataClassification::Internal,
            maximum_tool_maturity: ToolMaturity::ReadOnly,
            approval_requirement: crate::AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: None,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: true,
            allow_byok: false,
            budget: crate::AiRuleBudgetCeilings {
                maximum_steps: Some(10),
                maximum_duration_seconds: Some(3_600),
                maximum_output_tokens: Some(1_000),
                maximum_cost_microunits: Some(1_000),
                maximum_provider_calls: Some(10),
                maximum_tool_units: Some(10),
                maximum_web_search_calls: Some(0),
                maximum_image_units: Some(0),
            },
        },
        Vec::new(),
    )
    .expect("test rules")
}

fn test_rule_usage() -> AiRuleRunUsage {
    serde_json::from_value(json!({
        "startedAtUnix": TEST_NOW,
        "providerCalls": 1,
        "steps": 1,
        "outputTokens": 1,
        "costMicrounits": 0,
        "toolUnits": 0,
        "webSearchCalls": 0,
        "imageUnits": 0
    }))
    .expect("test rule usage")
}

#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
struct WaitFixture {
    database: Database<AiOrmBackend>,
    service: Arc<OrmAiSubscriptionWaitService>,
    run_service: OrmAiRunService,
    runtime: Arc<crate::AiRuntime>,
    sources: Arc<AiReplayableSubscriptionSourceRegistry>,
    source: TestReplaySource,
    principal: AuthPrincipal,
    scope: AiScope,
    clock: Arc<FixedClock>,
    principal_active: Arc<TestIdentity>,
    access_allowed: Arc<AtomicBool>,
    capability_id: AiToolId,
    capability_fingerprint: String,
    provider_name: String,
    rules: crate::AiResolvedRuleSet,
    provider_sessions: Arc<TestProviderSessions>,
    semantics: GraphqlSemanticCatalog,
    capability_catalog: crate::AiGraphqlSubscriptionCapabilityCatalog,
    target_id: crate::GraphqlExecutionTargetId,
    broker: Arc<crate::AiCapabilityDiscoveryBroker>,
    broker_index: Arc<brokered_support::WaitCurrentIndex>,
    broker_allowed: Arc<AtomicBool>,
    broker_revoke_after_next: Arc<AtomicBool>,
    broker_version: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(not(feature = "sqlite"))]
    _server: crate::durable_database::OwnedServer,
}

/// The finished SDL of the fixture's one replayable subscription.
const WAIT_SDL: &str = "schema { query: Query, subscription: Subscription }\n\
                   type Query { health: Boolean! }\n\
                   type Subscription { ParentChanged(id: ID): Parent! }\n\
                   type Parent { id: String!, name: String! }";

/// A runtime over `catalog`, or over no subscription capability at all,
/// whose target policy admits the replayable subscriptions of `bound`.
#[allow(clippy::too_many_arguments)]
async fn subscription_runtime(
    database: &Database<AiOrmBackend>,
    principal: &AuthPrincipal,
    principal_active: &Arc<TestIdentity>,
    access_allowed: &Arc<AtomicBool>,
    clock: &Arc<FixedClock>,
    target_id: &crate::GraphqlExecutionTargetId,
    bound: &crate::AiGraphqlSubscriptionCapabilityCatalog,
    catalog: Option<&crate::AiGraphqlSubscriptionCapabilityCatalog>,
    maximum_classification: DataClassification,
) -> crate::AiRuntime {
    let mut tool_catalog = crate::AiToolCatalog::new();
    if let Some(catalog) = catalog {
        tool_catalog
            .register_subscription_capability_catalog(catalog)
            .expect("subscription catalog registers");
    }
    let mut generated_policy = crate::AiGeneratedGraphqlTargetPolicySet::new();
    generated_policy
        .bind(
            crate::AiGeneratedGraphqlTargetPolicyBinding::new(
                target_id.clone(),
                bound.finished_schema_fingerprint(),
                bound.semantic_catalog_fingerprint(),
            )
            .expect("target binding")
            .allow_replayable_subscriptions(),
        )
        .expect("target policy binds");
    let mut targets = crate::GraphqlExecutionTargetRegistry::new();
    targets
        .register(crate::GraphqlExecutionTarget {
            id: target_id.clone(),
            class: crate::GraphqlExecutionTargetClass::Local,
            audience: None,
            resource_type: None,
            resource_id: None,
            schema_fingerprint: bound.finished_schema_fingerprint().to_owned(),
        })
        .expect("target registers");
    let runtime = crate::AiRuntime::builder()
        .principal_resolver(Arc::new(TestPrincipalResolver {
            principal: principal.clone(),
            active: principal_active.clone(),
            clock: clock.clone(),
        }))
        .access_policy(Arc::new(TestAccess(access_allowed.clone())))
        .tool_authorization_policy(Arc::new(TestToolPolicy))
        .request_context_factory(Arc::new(TestContextFactory))
        .graphql_executor(Arc::new(TestGraphqlExecutor))
        .graphql_targets(targets)
        .egress_policy(Arc::new(TestEgress))
        .deployment_egress(crate::AiDeploymentEgressBoundary {
            allowed_destination_trust: BTreeSet::from([crate::AiDestinationTrust::Local]),
            allowed_capabilities: BTreeSet::from([crate::AiEgressCapability::ToolResult]),
            maximum_classification,
            maximum_bytes: 64 * 1024,
            maximum_attachments: 0,
        })
        .maximum_tool_maturity(ToolMaturity::ReadOnly)
        .generated_graphql_target_policy(generated_policy)
        .tool_catalog(tool_catalog)
        .secret_store(Arc::new(crate::EnvironmentSecretStore::new()))
        .content_protection_policy_resolver(Arc::new(FaultyProtection(principal_active.clone())))
        .content_protector(Arc::new(FaultyProtection(principal_active.clone())))
        .build()
        .expect("subscription runtime builds");
    runtime
        .start_gate()
        .open(&crate::orm_runtime_recovery::open_test_epoch(database).await)
        .expect("runtime opens");
    runtime
}

async fn wait_fixture() -> WaitFixture {
    wait_fixture_with_limits(AiSubscriptionWaitLimits::default()).await
}

async fn wait_fixture_with_limits(limits: AiSubscriptionWaitLimits) -> WaitFixture {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("subscription-wait SQLite opens");
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database()
        .await
        .expect("owned database is required for subscription-wait parity");
    let module = crate::AiSchemaModule;
    let migration = database
        .schema()
        .plan_migration_to_entities(
            "subscription-wait-test-v1",
            "durable subscription wait behavioral test",
            module.entities(),
        )
        .await
        .expect("AI schema plans");
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&migration, ApplyOptions::default())
        .await
        .expect("AI schema applies");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &migration).await;
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    let now = OffsetDateTime::from_unix_timestamp(TEST_NOW).expect("test timestamp");
    let clock = Arc::new(FixedClock::new(now));
    let principal = test_principal();
    let scope =
        AiScope::new("workspace", "subscription-workspace").with_tenant_id("tenant-subscription");
    let rules = test_rules(scope.clone());
    wait_fixture_on(
        database,
        principal,
        scope,
        clock,
        rules,
        Arc::new(TestEgressAudit),
        limits,
        #[cfg(not(feature = "sqlite"))]
        server,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn wait_fixture_on(
    database: Database<AiOrmBackend>,
    principal: AuthPrincipal,
    scope: AiScope,
    clock: Arc<FixedClock>,
    rules: crate::AiResolvedRuleSet,
    audit: Arc<dyn AiEgressDecisionAudit>,
    limits: AiSubscriptionWaitLimits,
    #[cfg(not(feature = "sqlite"))] server: crate::durable_database::OwnedServer,
) -> WaitFixture {
    let principal_active = Arc::new(TestIdentity {
        active: AtomicBool::new(true),
        answers: std::sync::Mutex::new(None),
        protection: std::sync::Mutex::new(None),
    });
    let access_allowed = Arc::new(AtomicBool::new(true));
    let semantics = test_semantics();
    let target_id =
        crate::GraphqlExecutionTargetId::parse("subscription.graphql").expect("target ID");
    let sdl = WAIT_SDL;
    let capability_catalog = crate::AiGraphqlSubscriptionCapabilityCatalog::compile(
        "subscription-test",
        target_id.clone(),
        sdl,
        &semantics,
        crate::AiGraphqlSubscriptionCapabilityLimits::default(),
    )
    .expect("subscription capabilities compile");
    let capability = capability_catalog
        .capabilities()
        .next()
        .expect("subscription capability")
        .clone();
    let plan = json!({
        "arguments": {"id": "wanted"},
        "fields": {"id": true, "name": true},
        "relationships": {},
        "condition": {"field": "id", "operator": "equal", "value": "wanted"},
        "timeoutSeconds": 60,
        "maximumEvents": 2
    });
    let compiled = capability
        .compile(plan.clone())
        .expect("subscription plan compiles");
    let operation_fingerprint = compiled
        .descriptor()
        .graphql_contract
        .as_ref()
        .and_then(crate::GraphqlOperationContract::semantic_operation)
        .expect("semantic operation binding")
        .operation_fingerprint()
        .to_owned();
    let source = TestReplaySource {
        items: Arc::new(Mutex::new(VecDeque::new())),
        opened_positions: Arc::new(Mutex::new(Vec::new())),
        captured_requests: Arc::new(Mutex::new(Vec::new())),
        on_open: Arc::new(Mutex::new(None)),
        unavailable: Arc::new(Mutex::new(None)),
        stalled: Arc::new(AtomicBool::new(false)),
    };
    let source_descriptor = crate::AiReplayableSubscriptionSourceDescriptor::new(
        "subscription-test-source",
        "v1",
        target_id.clone(),
        operation_fingerprint,
    )
    .expect("source descriptor");
    let mut sources = crate::AiReplayableSubscriptionSourceRegistry::new();
    sources
        .register(source_descriptor, Arc::new(source.clone()))
        .expect("source registers");
    let mut tool_catalog = crate::AiToolCatalog::new();
    tool_catalog
        .register_subscription_capability_catalog(&capability_catalog)
        .expect("subscription catalog registers");
    let provider_name = "parent_changed".to_owned();
    let definition = tool_catalog
        .subscription_capability_model_definition(capability.id(), provider_name.clone())
        .expect("provider model definition");
    let runtime = subscription_runtime(
        &database,
        &principal,
        &principal_active,
        &access_allowed,
        &clock,
        &target_id,
        &capability_catalog,
        Some(&capability_catalog),
        DataClassification::Internal,
    )
    .await;
    let run_service = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
            .expect("run limits"),
    );
    let provider_sessions = Arc::new(TestProviderSessions {
        database: database.clone(),
        parks: AtomicUsize::new(0),
        confirmations: AtomicUsize::new(0),
        cleanup_requests: AtomicUsize::new(0),
        invalidate_registration_after_park: AtomicBool::new(false),
    });
    let runtime = Arc::new(runtime);
    let sources = Arc::new(sources);
    let broker_index = Arc::new(brokered_support::WaitCurrentIndex::compiled(
        &target_id,
        &semantics,
        &capability_catalog,
    ));
    let broker_allowed = Arc::new(AtomicBool::new(true));
    let broker_revoke_after_next = Arc::new(AtomicBool::new(false));
    let broker_version = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let broker = Arc::new(
        crate::AiCapabilityDiscoveryBroker::new(
            Arc::new(TestPrincipalResolver {
                principal: principal.clone(),
                active: principal_active.clone(),
                clock: clock.clone(),
            }),
            broker_index.clone(),
            Arc::new(brokered_support::WaitBrokerAuthority {
                allowed: broker_allowed.clone(),
                revoke_after_next: broker_revoke_after_next.clone(),
                version: broker_version.clone(),
            }),
            clock.clone(),
            Duration::seconds(30),
        )
        .expect("broker")
        .with_revocation_version(Arc::new(brokered_support::WaitRevocationVersion(
            broker_version.clone(),
        ))),
    );
    let service = Arc::new(
        OrmAiSubscriptionWaitService::new(
            run_service.clone(),
            runtime.clone(),
            sources.clone(),
            Arc::new(TestRules(rules.clone())),
            audit,
            clock.clone(),
            limits,
        )
        .with_provider_session_service(provider_sessions.clone())
        .with_capability_broker(broker.clone()),
    );
    WaitFixture {
        database,
        service,
        run_service,
        runtime,
        sources,
        source,
        principal,
        scope,
        clock,
        principal_active,
        access_allowed,
        capability_id: capability.id().clone(),
        capability_fingerprint: definition.fingerprint,
        provider_name,
        rules,
        provider_sessions,
        semantics,
        capability_catalog,
        target_id,
        broker,
        broker_index,
        broker_allowed,
        broker_revoke_after_next,
        broker_version,
        #[cfg(not(feature = "sqlite"))]
        _server: server,
    }
}

#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
impl WaitFixture {
    fn service_with_limits(
        &self,
        limits: AiSubscriptionWaitLimits,
    ) -> OrmAiSubscriptionWaitService {
        OrmAiSubscriptionWaitService::new(
            self.run_service.clone(),
            self.runtime.clone(),
            self.sources.clone(),
            Arc::new(TestRules(self.rules.clone())),
            Arc::new(TestEgressAudit),
            self.clock.clone(),
            limits,
        )
        .with_provider_session_service(self.provider_sessions.clone())
    }
    async fn register(&self) -> AiRegisteredSubscriptionWait {
        self.register_mode(false)
            .await
            .expect("stateless wait registers")
    }

    async fn register_retained(&self) -> AiRegisteredSubscriptionWait {
        self.register_mode(true)
            .await
            .expect("retained wait registers")
    }

    async fn register_mode(&self, retained: bool) -> Result<AiRegisteredSubscriptionWait, AiError> {
        let lease = self.start_lease().await;
        let plan = json!({
            "arguments": {"id": "wanted"},
            "fields": {"id": true, "name": true},
            "relationships": {},
            "condition": {"field": "id", "operator": "equal", "value": "wanted"},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let result = AiProviderCallResult::test_result(
            &lease,
            None,
            "subscription-response-1",
            vec![("subscription-call-1", self.capability_id.as_str(), plan)],
        )
        .test_with_tool_binding(
            0,
            self.provider_name.clone(),
            self.capability_fingerprint.clone(),
        );
        let result = if retained {
            result.test_with_provider_session_claim(crate::AiProviderSessionClaim {
                binding_id: Uuid::new_v4(),
                session_id: lease.session_id(),
                run_id: lease.run_id(),
                attempt_id: lease.attempt_id(),
                run_lease_generation: lease.lease_generation(),
                binding_claim_generation: 1,
                binding_row_version: 1,
                claim_expires_at: self.clock.now() + Duration::minutes(5),
                through_message_sequence: 0,
                transcript_fingerprint: "a".repeat(64),
                principal_reference: lease.principal_reference().clone(),
                descriptor: crate::AiProviderSessionDescriptor::new(
                    crate::ProviderKind::OpenAi,
                    "test-profile",
                    "coordinator-test-model",
                    "b".repeat(64),
                    "responses/v1",
                    "c".repeat(64),
                )
                .expect("provider-session descriptor"),
            })
        } else {
            result
        };
        self.register_result(
            &self.service,
            &self.rules,
            &lease,
            result,
            None,
            test_rule_usage(),
        )
        .await
    }

    /// A started run lease of a fresh active session.
    async fn start_lease(&self) -> AiRunLease {
        let session_id = AiSessionId::new();
        let run_id = crate::AiRunId::new();
        let input_message_id = Uuid::new_v4();
        AiSessionRecord::insert(
            &self.database,
            CreateAiSessionRecordInput {
                execution_selection: None,
                id: session_id.0,
                owner_principal_kind: "user".to_owned(),
                owner_subject: self.principal.subject().to_owned(),
                tenant_id: self.scope.tenant_id.clone(),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                title: "Subscription wait test".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "active".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: self.clock.now().unix_timestamp(),
                archived_at: None,
                deleted_at: None,
            },
        )
        .await
        .expect("test session inserts");
        AiRunRecord::insert(
            &self.database,
            CreateAiRunRecordInput {
                effect_free_generation: None,
                assistant_output_generation: None,
                recovery_epoch_id: None,
                execution_selection: None,
                id: run_id.0,
                session_id: session_id.0,
                input_message_id,
                principal_reference: serde_json::to_value(self.principal.reference())
                    .expect("principal reference serializes"),
                state: AiRunState::Queued.as_str().to_owned(),
                attempt_id: None,
                lease_owner: None,
                lease_generation: 0,
                lease_expires_at: None,
                lease_heartbeat_at: None,
                retry_count: 0,
                next_attempt_at: Some(self.clock.now().unix_timestamp()),
                error_code: None,
                latest_checkpoint_id: None,
                cancellation_request_id: None,
                cancellation_requested_at: None,
                recovery_examined_at: 0,
            },
        )
        .await
        .expect("test run inserts");
        let lease = self
            .run_service
            .claim_next("subscription-registration-worker")
            .await
            .expect("run claim succeeds")
            .expect("queued run exists");
        self.run_service.start(&lease).await.expect("run starts")
    }

    /// Settles `result` as the persisted provider turn of `lease` and
    /// registers its one call through `service`.
    async fn register_result(
        &self,
        service: &OrmAiSubscriptionWaitService,
        rules: &crate::AiResolvedRuleSet,
        lease: &AiRunLease,
        result: AiProviderCallResult,
        delivery: Option<crate::AiCapabilityDeliveryTurn>,
        usage: AiRuleRunUsage,
    ) -> Result<AiRegisteredSubscriptionWait, AiError> {
        let budget = AiBudgetReservationRecord::insert(
            &self.database,
            CreateAiBudgetReservationRecordInput {
                budget_counter_ids: json!([]),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                tenant_id: self.scope.tenant_id.clone(),
                principal_kind: "user".to_owned(),
                principal_subject: self.principal.subject().to_owned(),
                session_id: lease.session_id().0,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: result.provider_kind().as_str().to_owned(),
                provider_model: result.provider_model().to_owned(),
                reasoning_effort: result.reasoning_effort().as_str().to_owned(),
                pricing_policy_version: "subscription-pricing-v1".to_owned(),
                reserved_input_tokens: 1,
                reserved_output_tokens: 1,
                reserved_tool_units: 1,
                reserved_image_units: 0,
                reserved_cost_microunits: 1,
                reserved_runs: 1,
                actual_input_tokens: Some(1),
                actual_cached_input_tokens: Some(0),
                actual_output_tokens: Some(1),
                actual_tool_units: Some(0),
                actual_image_units: Some(0),
                actual_cost_microunits: Some(0),
                actual_runs: Some(1),
                idempotency_key: format!("subscription-budget-{}", Uuid::new_v4()),
                state: "committed".to_owned(),
                expires_at: (self.clock.now() + Duration::hours(1)).unix_timestamp(),
                reconciled_at: Some(self.clock.now().unix_timestamp()),
                settlement_examined_at: 0,
            },
        )
        .await
        .expect("test budget inserts");
        let result = result.test_with_budget_reservation(crate::AiBudgetReservationId(budget.id));
        let source_checkpoint_id = Uuid::new_v4();
        let protected_state = json!({
            "protection": "database_managed",
            "value": {"providerTurn": 1}
        });
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            source_checkpoint_id,
            "provider_turn_persisted",
            result.provider_kind().as_str(),
            result.provider_model(),
            result.provider_response_id(),
            result.budget_reservation_id().0,
            &protected_state,
        )
        .expect("provider checkpoint hashes");
        let lease = self
            .run_service
            .append_coordinator_checkpoint(
                lease,
                crate::PreparedCoordinatorCheckpoint {
                    id: source_checkpoint_id,
                    checkpoint_kind: "provider_turn_persisted".to_owned(),
                    provider_kind: result.provider_kind().as_str().to_owned(),
                    provider_model: result.provider_model().to_owned(),
                    provider_response_id: result.provider_response_id().map(str::to_owned),
                    retained_response_profile: None,
                    budget_reservation_id: result.budget_reservation_id().0,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: Vec::new(),
                    native_binding: None,
                },
            )
            .await?;
        let resolution =
            AiAgentRuleResolution::new(rules.clone(), self.clock.now()).expect("rule resolution");
        let context = AiSubscriptionWaitRegistrationContext::new(
            self.scope.clone(),
            "subscription-wait-correlation",
            AiToolResultEgressRoute::new(
                "test-profile",
                "local-test",
                crate::AiDestinationTrust::Local,
                "continue_subscription_wait",
                "none",
                "egress-v1",
            )
            .expect("egress route"),
            resolution,
            usage,
            1,
            1,
        )?;
        let context = match delivery {
            Some(delivery) => context.with_capability_delivery(delivery),
            None => context,
        };
        service.register_wait(&lease, &result, context).await
    }

    fn event(&self, sequence: i64, id: &str) -> AiReplayableSubscriptionSourceItem {
        let position = AiSubscriptionReplayPosition::new(
            json!({"sequence": sequence}),
            json!({"head": sequence}),
        )
        .expect("event position");
        AiReplayableSubscriptionSourceItem::Event(
            AiReplayableSubscriptionEvent::new(
                format!("event-{sequence}"),
                position,
                json!({"ParentChanged": {"id": id, "name": format!("Name {sequence}")}}),
            )
            .expect("source event"),
        )
    }
}

#[cfg(feature = "sqlite")]
impl WaitFixture {
    fn set_rules(&mut self, configure: impl FnOnce(&mut crate::AiRuleConstraints)) {
        let mut constraints = self.rules.constraints().clone();
        configure(&mut constraints);
        self.rules = crate::AiResolvedRuleSet::new(self.scope.clone(), constraints, Vec::new())
            .expect("test rules");
        Arc::get_mut(&mut self.service)
            .expect("fixture owns the wait service")
            .rule_service = Arc::new(TestRules(self.rules.clone()));
    }
}

async fn break_waiter_run_graph(database: &Database<AiOrmBackend>, run_id: Uuid) {
    let run = AiRunRecord::find_by_id(database, &run_id)
        .await
        .expect("run lookup")
        .expect("parked run should exist");
    database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &run.id,
                    run.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        latest_checkpoint_id: Some(None),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test run-graph break should commit");
}

async fn set_owner_inbox_stream_head(
    database: &Database<AiOrmBackend>,
    principal: &AuthPrincipal,
    stream_head: i64,
) {
    let (principal_kind, principal_subject) = principal_identity(principal);
    let principal_subject = principal_subject.to_owned();
    let streams = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiInboxStreamRecord>()
                    .filter(AiInboxStreamRecordWhereInput {
                        principal_kind: Some(StringFilter {
                            eq: Some(principal_kind),
                            ..Default::default()
                        }),
                        principal_subject: Some(StringFilter {
                            eq: Some(principal_subject),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .default_order()
                    .internal_limit(4)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("inbox stream lookup should succeed");
    let stream = streams
        .into_iter()
        .next()
        .expect("owner inbox stream should exist after triage settle");
    database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let updated = tx
                    .compare_and_swap::<AiInboxStreamRecord>(
                        &stream.id,
                        stream.row_version,
                        AiInboxStreamRecordWhereInput::default(),
                        UpdateAiInboxStreamRecordInput {
                            stream_head: Some(stream_head),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                Ok(())
            })
        })
        .await
        .expect("inbox stream update should commit");
}

async fn load_waiter_audit_events(
    database: &Database<AiOrmBackend>,
    action: &str,
) -> Vec<AiAuditEventRecord> {
    let action = action.to_owned();
    database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .filter(AiAuditEventRecordWhereInput {
                        action: Some(StringFilter {
                            eq: Some(action),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .default_order()
                    .internal_limit(50)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("audit events should query")
}
