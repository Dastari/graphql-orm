//! Regression tests preserving current-principal outages through tool admission.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{
    AccessTokenGrantKind, AccessTokenMetadata, AuthError, AuthPrincipal, AuthUser,
    CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    AiMutationExecutionPolicy, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::types::AiPreparedGraphqlMutation;
use crate::{
    AiAccessDecision, AiAccessPolicy, AiApplicationToolFailureCode,
    AiApplicationToolFailureEnvelope, AiApprovalBinding, AiApprovalGrant, AiApprovalId,
    AiApprovalRule, AiApprovalState, AiContentProtectionMode, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiCustomInputDisclosure, AiDeploymentEgressBoundary,
    AiDestinationTrust, AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape,
    AiEgressCapability, AiEgressDecision, AiEgressManifest, AiEgressPolicy, AiError,
    AiGeneratedGraphqlTargetPolicyBinding, AiGeneratedGraphqlTargetPolicySet,
    AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapabilityLimits,
    AiGraphqlQueryCapabilityOptions, AiRunId, AiRuntime, AiRuntimeReadinessProof, AiScope,
    AiSessionAction, AiSessionId, AiToolAuthorizationDecision, AiToolAuthorizationPolicy,
    AiToolCallId, AiToolCatalog, AiToolDescriptor, AiToolExecutionProvenance, AiToolOperationKind,
    AiToolRisk, AuthenticatedGraphqlExecutor, ConsumedAiApproval, DataClassification,
    DatabaseManagedContentProtector, EnvironmentSecretStore, GraphqlExecutionTarget,
    GraphqlExecutionTargetClass, GraphqlExecutionTargetId, GraphqlExecutionTargetRegistry,
    GraphqlInvocationContext, GraphqlOperationContract, ToolExecutionError, ToolGraphqlRequest,
    ToolGraphqlResponse, ToolMaturity, ToolPreExecutionRejectionReason,
};

const TEST_SDL: &str = r#"
schema { query: Query mutation: Mutation }
type Query { record(id: ID!): Record! }
type Mutation { updateRecord(id: ID!): Record! }
type Record { recordId: ID! subject: String! }
"#;

const GENERATED_MUTATION_SDL: &str = r#"
schema { query: Query mutation: Mutation }
type Query { health: Boolean! }
type Mutation { CreateRecord(input: RecordInput!): Record! }
input RecordInput { subject: String! }
type Record { recordId: ID! subject: String! }
"#;

fn compiled_mutation_catalog(
    target_id: GraphqlExecutionTargetId,
) -> (GraphqlSemanticCatalog, AiGraphqlMutationCapabilityCatalog) {
    let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named(
            scalar_name,
            GraphqlSemanticTypeKind::Scalar,
            false,
        ),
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
        has_field_policy: false,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed application record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: vec![scalar("recordId", "ID"), scalar("subject", "String")].into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Mutation,
        "CreateRecord",
        "Create one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "input".to_owned(),
            description: "Reviewed record input.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named(
                "RecordInput",
                GraphqlSemanticTypeKind::Object,
                false,
            ),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test mutation semantics")
    .with_ai_mutation_execution(AiMutationExecutionPolicy::ApprovalRequired)
    .expect("mutation classification");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test semantic catalog");
    let catalog = AiGraphqlMutationCapabilityCatalog::compile_with_options(
        "generated",
        target_id,
        GENERATED_MUTATION_SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
        AiGraphqlQueryCapabilityOptions::default().with_custom_input_disclosure(
            AiCustomInputDisclosure::new()
                .with_exportable_field("RecordInput", "subject")
                .expect("input field"),
        ),
    )
    .expect("compile mutation capability catalog");
    (semantics, catalog)
}

type AuthErrorCase = (&'static str, fn() -> AuthError);

#[derive(Clone)]
enum ResolverBehavior {
    Allow(AuthPrincipal),
    Error(fn() -> AuthError),
    WrongReference(AuthPrincipal, Box<PrincipalReference>),
    ExpiredResolved(AuthPrincipal),
}

struct ConfigurableResolver {
    behavior: Mutex<ResolverBehavior>,
    calls: AtomicUsize,
}

impl ConfigurableResolver {
    fn new(behavior: ResolverBehavior) -> Self {
        Self {
            behavior: Mutex::new(behavior),
            calls: AtomicUsize::new(0),
        }
    }

    fn set(&self, behavior: ResolverBehavior) {
        *self.behavior.lock().expect("resolver behavior lock") = behavior;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl CurrentPrincipalResolver for ConfigurableResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let behavior = self
            .behavior
            .lock()
            .expect("resolver behavior lock")
            .clone();
        match behavior {
            ResolverBehavior::Allow(principal) => {
                ResolvedPrincipal::new(reference.clone(), principal, OffsetDateTime::now_utc())
            }
            ResolverBehavior::Error(make_error) => Err(make_error()),
            ResolverBehavior::WrongReference(principal, wrong_ref) => {
                ResolvedPrincipal::new(*wrong_ref, principal, OffsetDateTime::now_utc())
            }
            ResolverBehavior::ExpiredResolved(principal) => {
                // `ResolvedPrincipal::new` accepts a timestamp predating expiry,
                // simulating a resolver that returned a stale cached principal.
                ResolvedPrincipal::new(
                    reference.clone(),
                    principal,
                    OffsetDateTime::UNIX_EPOCH + Duration::days(1),
                )
            }
        }
    }
}

struct CountingPolicy {
    calls: AtomicUsize,
}

#[async_trait]
impl AiToolAuthorizationPolicy for CountingPolicy {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        _variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision {
        self.calls.fetch_add(1, Ordering::SeqCst);
        AiToolAuthorizationDecision::allow(
            "outage_test_allow",
            "policy-v1",
            format!("auth-state-{}", principal.principal().subject()),
        )
    }
}

struct CountingContextFactory {
    calls: AtomicUsize,
}

#[async_trait]
impl crate::GraphqlRequestContextFactory for CountingContextFactory {
    async fn build(
        &self,
        principal: &ResolvedPrincipal,
        _target: &GraphqlExecutionTarget,
        _request: &ToolGraphqlRequest,
    ) -> Result<crate::GraphqlRequestContext, ToolExecutionError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(crate::GraphqlRequestContext::new(
            principal.principal().subject().to_owned(),
        ))
    }
}

struct CountingExecutor {
    calls: AtomicUsize,
}

#[async_trait]
impl AuthenticatedGraphqlExecutor for CountingExecutor {
    async fn execute(
        &self,
        context: crate::GraphqlRequestContext,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let subject = context
            .downcast_ref::<String>()
            .ok_or(ToolExecutionError::RequestContext)?;
        let data = if request.document.contains("updateRecord") {
            json!({
                "updateRecord": {
                    "recordId": request.variables.get("recordId"),
                    "subject": subject,
                }
            })
        } else {
            json!({
                "record": {
                    "recordId": request.variables.get("recordId"),
                    "subject": subject,
                }
            })
        };
        Ok(ToolGraphqlResponse {
            data,
            error_codes: Vec::new(),
            application_audit_ref: Some("audit-outage-test".to_owned()),
        })
    }
}

struct AllowAccess;

#[async_trait]
impl AiAccessPolicy for AllowAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("outage_test", "access-v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("outage_test", "access-v1")
    }
}

struct AllowEgress;

#[async_trait]
impl AiEgressPolicy for AllowEgress {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        manifest: &AiEgressManifest,
    ) -> AiEgressDecision {
        AiEgressDecision::allow(manifest, "egress-v1", principal.principal().subject())
    }
}

struct ReadyProtectionPolicy;

#[async_trait]
impl AiContentProtectionPolicyResolver for ReadyProtectionPolicy {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

fn live_user(subject: &str, tenant_id: &str, expires_at: OffsetDateTime) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::from_u128(42))
            .with_roles(["reader", "writer"])
            .with_scopes(["records.read", "records.write"])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                jti: Some("token-outage-1".to_owned()),
                session_family_id: Some("family-outage-1".to_owned()),
                grant_kind: Some(AccessTokenGrantKind::UserSession),
                session_version: Some("v1".to_owned()),
                tenant_id: Some(tenant_id.to_owned()),
                resource_type: Some("workspace".to_owned()),
                resource_id: Some("ws-1".to_owned()),
                expires_at: Some(expires_at),
                ..Default::default()
            }),
    )
}

struct Fixture {
    runtime: AiRuntime,
    resolver: Arc<ConfigurableResolver>,
    policy: Arc<CountingPolicy>,
    context_factory: Arc<CountingContextFactory>,
    executor: Arc<CountingExecutor>,
    principal: AuthPrincipal,
    scope: AiScope,
    query_descriptor: AiToolDescriptor,
    automatic_mutation_descriptor: AiToolDescriptor,
    approved_mutation_descriptor: AiToolDescriptor,
    prepared_mutation: AiPreparedGraphqlMutation,
}

fn fixture(behavior: ResolverBehavior) -> Fixture {
    let principal = live_user(
        "owner-subject",
        "tenant-1",
        OffsetDateTime::now_utc() + Duration::hours(1),
    );
    let scope = AiScope::new("tenant", "tenant-1").with_tenant_id("tenant-1");
    let target_id = GraphqlExecutionTargetId::parse("local.app").expect("target id");
    let schema_fingerprint = crate::finished_schema_fingerprint(TEST_SDL);
    let mut targets = GraphqlExecutionTargetRegistry::new();
    targets
        .register(GraphqlExecutionTarget {
            id: target_id.clone(),
            class: GraphqlExecutionTargetClass::Local,
            audience: None,
            resource_type: None,
            resource_id: None,
            schema_fingerprint: schema_fingerprint.clone(),
        })
        .expect("register target");

    let args_schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"recordId": {"type": "string"}},
        "required": ["recordId"],
        "additionalProperties": false
    });

    let public_obj = AiDisclosureRule::exportable(DataClassification::Public);
    let internal_obj = AiDisclosureRule::exportable(DataClassification::Internal);

    let query_doc =
        "query ReadRecord($recordId: ID!) { record(id: $recordId) { recordId subject } }";
    let query_disclosure = AiDisclosureSchema::new(
        "record-read-v1",
        AiDisclosureShape::object(
            public_obj,
            [(
                "record".to_owned(),
                AiDisclosureShape::object(
                    internal_obj,
                    [
                        ("recordId".to_owned(), AiDisclosureShape::scalar(public_obj)),
                        (
                            "subject".to_owned(),
                            AiDisclosureShape::scalar(internal_obj),
                        ),
                    ],
                ),
            )],
        ),
    )
    .expect("query disclosure");
    let query_contract = GraphqlOperationContract::new(
        target_id.clone(),
        &schema_fingerprint,
        "ReadRecord",
        query_doc,
        "record-read-projection-v1",
        query_disclosure.fingerprint(),
    )
    .expect("query contract");
    let query_descriptor = AiToolDescriptor::new(
        "records.read",
        "Read one record",
        AiToolOperationKind::Query,
        query_doc,
        args_schema.clone(),
    )
    .expect("query descriptor")
    .with_result_projection("record-read-projection-v1")
    .with_graphql_contract(query_contract);

    let mutation_doc = "mutation UpdateRecord($recordId: ID!) { updateRecord(id: $recordId) { recordId subject } }";
    let mutation_disclosure = AiDisclosureSchema::new(
        "record-write-v1",
        AiDisclosureShape::object(
            public_obj,
            [(
                "updateRecord".to_owned(),
                AiDisclosureShape::object(
                    internal_obj,
                    [
                        ("recordId".to_owned(), AiDisclosureShape::scalar(public_obj)),
                        (
                            "subject".to_owned(),
                            AiDisclosureShape::scalar(internal_obj),
                        ),
                    ],
                ),
            )],
        ),
    )
    .expect("mutation disclosure");
    let mutation_contract = GraphqlOperationContract::new(
        target_id.clone(),
        &schema_fingerprint,
        "UpdateRecord",
        mutation_doc,
        "record-write-projection-v1",
        mutation_disclosure.fingerprint(),
    )
    .expect("mutation contract");

    let automatic_mutation_descriptor = AiToolDescriptor::new(
        "records.automatic_write",
        "Automatic low-risk record update",
        AiToolOperationKind::Mutation,
        mutation_doc,
        args_schema.clone(),
    )
    .expect("automatic mutation descriptor")
    .with_maturity(ToolMaturity::AutonomousWrite)
    .with_risk(AiToolRisk::LowRiskWrite, AiApprovalRule::None)
    .with_idempotent(false)
    .with_result_projection("record-write-projection-v1")
    .with_graphql_contract(mutation_contract.clone());

    let approved_mutation_descriptor = AiToolDescriptor::new(
        "records.approved_write",
        "Supervised record update requiring one-shot approval",
        AiToolOperationKind::Mutation,
        mutation_doc,
        args_schema,
    )
    .expect("approved mutation descriptor")
    .with_maturity(ToolMaturity::SupervisedWrite)
    .with_risk(AiToolRisk::NonIdempotentWrite, AiApprovalRule::OneShot)
    .with_idempotent(false)
    .with_result_projection("record-write-projection-v1")
    .with_graphql_contract(mutation_contract.clone());

    let mut catalog = AiToolCatalog::new();
    catalog
        .register_with_disclosure(TEST_SDL, query_descriptor.clone(), query_disclosure)
        .expect("register query");
    catalog
        .register_with_disclosure(
            TEST_SDL,
            automatic_mutation_descriptor.clone(),
            mutation_disclosure.clone(),
        )
        .expect("register automatic mutation");
    catalog
        .register_with_disclosure(
            TEST_SDL,
            approved_mutation_descriptor.clone(),
            mutation_disclosure.clone(),
        )
        .expect("register approved mutation");

    let generated_target_id =
        GraphqlExecutionTargetId::parse("generated.app").expect("generated target id");
    let (semantics, mutation_catalog) = compiled_mutation_catalog(generated_target_id.clone());
    targets
        .register(GraphqlExecutionTarget {
            id: generated_target_id.clone(),
            class: GraphqlExecutionTargetClass::Local,
            audience: None,
            resource_type: None,
            resource_id: None,
            schema_fingerprint: mutation_catalog.finished_schema_fingerprint().to_owned(),
        })
        .expect("register generated target");
    catalog
        .register_mutation_capability_catalog(&mutation_catalog)
        .expect("register generated mutation catalog");

    let resolver = Arc::new(ConfigurableResolver::new(behavior));
    let policy = Arc::new(CountingPolicy {
        calls: AtomicUsize::new(0),
    });
    let context_factory = Arc::new(CountingContextFactory {
        calls: AtomicUsize::new(0),
    });
    let executor = Arc::new(CountingExecutor {
        calls: AtomicUsize::new(0),
    });

    let mut generated_target_policy = AiGeneratedGraphqlTargetPolicySet::new();
    generated_target_policy
        .bind(
            AiGeneratedGraphqlTargetPolicyBinding::new(
                generated_target_id,
                mutation_catalog.finished_schema_fingerprint(),
                semantics.fingerprint,
            )
            .expect("target policy binding")
            .allow_approval_required_mutations(),
        )
        .expect("bind target policy");

    let runtime = AiRuntime::builder()
        .principal_resolver(resolver.clone())
        .access_policy(Arc::new(AllowAccess))
        .tool_authorization_policy(policy.clone())
        .request_context_factory(context_factory.clone())
        .graphql_executor(executor.clone())
        .graphql_targets(targets)
        .egress_policy(Arc::new(AllowEgress))
        .deployment_egress(AiDeploymentEgressBoundary {
            allowed_destination_trust: [AiDestinationTrust::Local].into(),
            allowed_capabilities: [AiEgressCapability::ToolResult].into(),
            maximum_classification: DataClassification::Internal,
            maximum_bytes: 16_384,
            maximum_attachments: 0,
        })
        .maximum_tool_maturity(ToolMaturity::AutonomousWrite)
        .generated_graphql_target_policy(generated_target_policy)
        .tool_catalog(catalog)
        .secret_store(Arc::new(EnvironmentSecretStore::new()))
        .content_protection_policy_resolver(Arc::new(ReadyProtectionPolicy))
        .content_protector(Arc::new(DatabaseManagedContentProtector))
        .build()
        .expect("build runtime");
    let proof = AiRuntimeReadinessProof::new(
        runtime
            .start_gate()
            .expected_module_fingerprint()
            .to_owned(),
        Uuid::new_v4(),
    );
    runtime.start_gate().open(&proof).expect("open start gate");

    let capability = mutation_catalog
        .capabilities()
        .next()
        .expect("compiled mutation capability");
    let prepared_mutation = runtime
        .prepare_mutation_capability(
            capability.id(),
            capability.fingerprint(),
            json!({
                "arguments": {"input": {"subject": "rec-9"}},
                "fields": {"recordId": true, "subject": true},
                "relationships": {}
            }),
            GraphqlInvocationContext {
                run_id: AiRunId::new(),
                tool_call_id: AiToolCallId::new(),
                scope: scope.clone(),
                correlation_id: "corr-prepared".to_owned(),
                causation_id: "cause-prepared".to_owned(),
                delegation_reference: None,
                idempotency_key: None,
            },
        )
        .expect("prepare generated mutation");

    Fixture {
        runtime,
        resolver,
        policy,
        context_factory,
        executor,
        principal,
        scope,
        query_descriptor,
        automatic_mutation_descriptor,
        approved_mutation_descriptor,
        prepared_mutation,
    }
}

fn request_for(
    descriptor: &AiToolDescriptor,
    scope: &AiScope,
    run_id: AiRunId,
    record_id: &str,
) -> ToolGraphqlRequest {
    let contract = descriptor.graphql_contract.clone().expect("contract");
    ToolGraphqlRequest {
        document: descriptor.document.clone(),
        operation_name: contract.operation_name.clone(),
        contract,
        variables: json!({"recordId": record_id}),
        invocation: GraphqlInvocationContext {
            run_id,
            tool_call_id: AiToolCallId::new(),
            scope: scope.clone(),
            correlation_id: "corr-outage-test".to_owned(),
            causation_id: "cause-outage-test".to_owned(),
            delegation_reference: None,
            idempotency_key: Some(format!("idem-{}", Uuid::new_v4())),
        },
    }
}

fn provenance_for(
    descriptor: &AiToolDescriptor,
    request: &ToolGraphqlRequest,
    _principal: &AuthPrincipal,
) -> (AiSessionId, AiToolExecutionProvenance) {
    let session_id = AiSessionId::new();
    let provenance = serde_json::from_value(json!({
        "session_id": session_id.0,
        "run_id": request.invocation.run_id.0,
        "tool_call_id": request.invocation.tool_call_id.0,
        "attempt_id": Uuid::new_v4(),
        "lease_generation": 1,
        "provider_kind": "open_ai",
        "provider_model": "test-model",
        "provider_profile_id": "test-profile",
        "provider_call_id": "provider-call-1",
        "provider_response_id": "resp-outage-1",
        "budget_reservation_id": Uuid::new_v4(),
        "execution_selection": null,
        "provider_registration_fingerprint": null,
        "tool_fingerprint": descriptor.fingerprint,
        "argument_hash": crate::tools::canonical_json_digest(&request.variables),
        "approval_id": null,
        "approval_binding_hash": null,
    }))
    .expect("build provenance");
    (session_id, provenance)
}

fn approval_for(
    session_id: AiSessionId,
    principal_reference: &PrincipalReference,
    descriptor: &AiToolDescriptor,
    request: &ToolGraphqlRequest,
    policy_version: &str,
    authorization_state_digest: &str,
) -> (ConsumedAiApproval, AiApprovalBinding) {
    let binding = AiApprovalBinding {
        tool_call_id: request.invocation.tool_call_id,
        session_id,
        scope: request.invocation.scope.clone(),
        tool_fingerprint: descriptor.fingerprint.clone(),
        argument_hash: crate::tools::canonical_json_digest(&request.variables),
        operation: descriptor.graphql_contract.clone().expect("contract"),
        principal_reference_fingerprint: AiApprovalBinding::principal_fingerprint(
            principal_reference,
        ),
        delegated_actor_subject: principal_reference.actor_subject.clone(),
        delegation_reference: request.invocation.delegation_reference.clone(),
        policy_version: policy_version.to_owned(),
        authorization_state_digest: authorization_state_digest.to_owned(),
        resources: Vec::new(),
        preview_hash: "6".repeat(64),
        broker_origin: None,
    };
    let now = OffsetDateTime::now_utc();
    let grant = AiApprovalGrant {
        id: AiApprovalId::new(),
        binding_hash: binding.stable_hash(),
        approver_subject: "approver-subject".to_owned(),
        state: AiApprovalState::Approved,
        approved_at: now - Duration::seconds(1),
        expires_at: now + Duration::minutes(5),
    };
    let consumed = ConsumedAiApproval::new(grant.authorize(&binding, now).expect("grant"), now);
    (consumed, binding)
}

#[tokio::test]
async fn execute_tool_preserves_principal_outage_without_and_with_provenance() {
    let fx = fixture(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    let reference = fx.principal.reference();

    for descriptor in [&fx.query_descriptor, &fx.automatic_mutation_descriptor] {
        // Without provenance: typed retryable ToolAuthorityUnavailable, never ReauthorizationFailed.
        let request = request_for(descriptor, &fx.scope, AiRunId::new(), "rec-1");
        let err = fx
            .runtime
            .execute_tool(&reference, &descriptor.id, request)
            .await
            .expect_err("principal outage must fail closed");
        assert!(
            matches!(err, AiError::ToolAuthorityUnavailable),
            "expected ToolAuthorityUnavailable for {}, got {err:?}",
            descriptor.id.as_str()
        );
        assert_eq!(err.public_code(), "AI_TOOL_AUTHORITY_UNAVAILABLE");
        let code = crate::classify_safe_application_tool_error(&err)
            .expect("authority outage is model-visible");
        assert_eq!(code, AiApplicationToolFailureCode::TemporarilyUnavailable);
        assert!(code.retryable());
        assert_eq!(
            AiApplicationToolFailureEnvelope::new(code).to_json(),
            json!({"version": 1, "ok": false, "code": "temporarily_unavailable", "retryable": true})
        );

        // With provenance: exact pre-execution TemporarilyUnavailable rejection, never AuthenticationRequired.
        let request = request_for(descriptor, &fx.scope, AiRunId::new(), "rec-2");
        let (_, provenance) = provenance_for(descriptor, &request, &fx.principal);
        let err = fx
            .runtime
            .execute_tool_with_provenance(&reference, &descriptor.id, request, Some(provenance))
            .await
            .expect_err("principal outage with provenance must fail closed");
        assert!(
            matches!(
                err,
                AiError::ToolRejectedBeforeExecution(ref proof)
                    if proof.reason() == ToolPreExecutionRejectionReason::TemporarilyUnavailable
            ),
            "expected TemporarilyUnavailable rejection for {}, got {err:?}",
            descriptor.id.as_str()
        );
    }

    // No policy, context factory, or executor ran during the outage, and no substitute principal was needed.
    assert_eq!(fx.policy.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);

    // Once the identity service recovers, the registered read executes cleanly.
    fx.resolver
        .set(ResolverBehavior::Allow(fx.principal.clone()));
    let request = request_for(&fx.query_descriptor, &fx.scope, AiRunId::new(), "rec-3");
    let result = fx
        .runtime
        .execute_tool(&reference, &fx.query_descriptor.id, request)
        .await
        .expect("query succeeds after outage");
    assert_eq!(result.response().data["record"]["recordId"], json!("rec-3"));
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn preauthorization_preserves_principal_outage_with_zero_execution() {
    let fx = fixture(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    let reference = fx.principal.reference();

    for descriptor in [
        &fx.query_descriptor,
        &fx.automatic_mutation_descriptor,
        &fx.approved_mutation_descriptor,
    ] {
        let request = request_for(descriptor, &fx.scope, AiRunId::new(), "rec-pre");
        let err = fx
            .runtime
            .preauthorize_tool(&reference, &descriptor.id, &request)
            .await
            .expect_err("preauthorize_tool must fail closed on outage");
        assert!(
            matches!(err, AiError::ToolAuthorityUnavailable),
            "expected ToolAuthorityUnavailable for preauthorize_tool({}), got {err:?}",
            descriptor.id.as_str()
        );
    }

    let err = fx
        .runtime
        .preauthorize_prepared_mutation(&reference, &fx.prepared_mutation)
        .await
        .expect_err("preauthorize_prepared_mutation must fail closed on outage");
    assert!(
        matches!(err, AiError::ToolAuthorityUnavailable),
        "expected ToolAuthorityUnavailable for preauthorize_prepared_mutation, got {err:?}"
    );

    assert_eq!(fx.policy.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn approved_execution_preserves_principal_outage_without_and_with_provenance_and_never_replays()
 {
    let fx = fixture(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    fx.resolver
        .set(ResolverBehavior::Allow(fx.principal.clone()));
    let reference = fx.principal.reference();

    // 1. Without provenance: outage produces ToolAuthorityUnavailable, zero executor calls,
    // and the spent one-shot approval cannot be replayed after recovery.
    let request = request_for(
        &fx.approved_mutation_descriptor,
        &fx.scope,
        AiRunId::new(),
        "rec-app-1",
    );
    let pre = fx
        .runtime
        .preauthorize_tool(&reference, &fx.approved_mutation_descriptor.id, &request)
        .await
        .expect("preauthorize while healthy");
    let (approval, binding) = approval_for(
        AiSessionId::new(),
        &reference,
        &fx.approved_mutation_descriptor,
        &request,
        pre.policy_version(),
        pre.authorization_state_digest(),
    );

    fx.resolver.set(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    let err = fx
        .runtime
        .execute_approved_tool(
            &reference,
            &fx.approved_mutation_descriptor.id,
            request.clone(),
            &approval,
            &binding,
        )
        .await
        .expect_err("approved execution must fail closed on outage");
    assert!(
        matches!(err, AiError::ToolAuthorityUnavailable),
        "expected ToolAuthorityUnavailable, got {err:?}"
    );
    assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);

    // Even after the identity service recovers, the same consumed approval cannot replay.
    fx.resolver
        .set(ResolverBehavior::Allow(fx.principal.clone()));
    let replay_err = fx
        .runtime
        .execute_approved_tool(
            &reference,
            &fx.approved_mutation_descriptor.id,
            request,
            &approval,
            &binding,
        )
        .await
        .expect_err("reusing consumed approval must be forbidden");
    assert!(matches!(replay_err, AiError::Forbidden));
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);

    // 2. With provenance: outage produces ToolRejectedBeforeExecution(TemporarilyUnavailable),
    // zero executor calls, and no replay after recovery.
    let request = request_for(
        &fx.approved_mutation_descriptor,
        &fx.scope,
        AiRunId::new(),
        "rec-app-2",
    );
    let (session_id, provenance) =
        provenance_for(&fx.approved_mutation_descriptor, &request, &fx.principal);
    let (approval, binding) = approval_for(
        session_id,
        &reference,
        &fx.approved_mutation_descriptor,
        &request,
        pre.policy_version(),
        pre.authorization_state_digest(),
    );

    fx.resolver.set(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    let err = fx
        .runtime
        .execute_approved_tool_with_provenance(
            &reference,
            &fx.approved_mutation_descriptor.id,
            request.clone(),
            &approval,
            &binding,
            Some(provenance.clone()),
        )
        .await
        .expect_err("approved execution with provenance must fail closed on outage");
    assert!(
        matches!(
            err,
            AiError::ToolRejectedBeforeExecution(ref proof)
                if proof.reason() == ToolPreExecutionRejectionReason::TemporarilyUnavailable
        ),
        "expected TemporarilyUnavailable rejection, got {err:?}"
    );
    assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);

    fx.resolver
        .set(ResolverBehavior::Allow(fx.principal.clone()));
    let replay_err = fx
        .runtime
        .execute_approved_tool_with_provenance(
            &reference,
            &fx.approved_mutation_descriptor.id,
            request,
            &approval,
            &binding,
            Some(provenance),
        )
        .await
        .expect_err("reusing consumed approval with provenance must be forbidden");
    assert!(matches!(replay_err, AiError::Forbidden));
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);

    // 3. An already-executed approved mutation must never replay or report an outage on reuse.
    let request = request_for(
        &fx.approved_mutation_descriptor,
        &fx.scope,
        AiRunId::new(),
        "rec-app-3",
    );
    let (approval, binding) = approval_for(
        AiSessionId::new(),
        &reference,
        &fx.approved_mutation_descriptor,
        &request,
        pre.policy_version(),
        pre.authorization_state_digest(),
    );
    fx.runtime
        .execute_approved_tool(
            &reference,
            &fx.approved_mutation_descriptor.id,
            request.clone(),
            &approval,
            &binding,
        )
        .await
        .expect("initial approved mutation succeeds");
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 1);

    fx.resolver.set(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    let resolver_calls_before = fx.resolver.calls();
    let replay_err = fx
        .runtime
        .execute_approved_tool(
            &reference,
            &fx.approved_mutation_descriptor.id,
            request,
            &approval,
            &binding,
        )
        .await
        .expect_err("already-executed approval must not replay during outage");
    assert!(matches!(replay_err, AiError::Forbidden));
    assert_eq!(fx.resolver.calls(), resolver_calls_before);
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 1);

    // 4. Prepared generated mutation approved execution: outage produces ToolAuthorityUnavailable,
    // zero executor calls, and no replay after recovery.
    fx.resolver
        .set(ResolverBehavior::Allow(fx.principal.clone()));
    let prepared = fx.prepared_mutation.clone();
    let pre_gen = fx
        .runtime
        .preauthorize_prepared_mutation(&reference, &prepared)
        .await
        .expect("preauthorize prepared mutation while healthy");
    let gen_binding = AiApprovalBinding {
        tool_call_id: prepared.request.invocation.tool_call_id,
        session_id: AiSessionId::new(),
        scope: prepared.request.invocation.scope.clone(),
        tool_fingerprint: prepared.capability_fingerprint.clone(),
        argument_hash: prepared.argument_hash().to_owned(),
        operation: prepared
            .descriptor
            .graphql_contract
            .clone()
            .expect("generated contract"),
        principal_reference_fingerprint: AiApprovalBinding::principal_fingerprint(&reference),
        delegated_actor_subject: reference.actor_subject.clone(),
        delegation_reference: prepared.request.invocation.delegation_reference.clone(),
        policy_version: pre_gen.policy_version().to_owned(),
        authorization_state_digest: pre_gen.authorization_state_digest().to_owned(),
        resources: Vec::new(),
        preview_hash: "6".repeat(64),
        broker_origin: None,
    };
    let now = OffsetDateTime::now_utc();
    let gen_grant = AiApprovalGrant {
        id: AiApprovalId::new(),
        binding_hash: gen_binding.stable_hash(),
        approver_subject: "approver-subject".to_owned(),
        state: AiApprovalState::Approved,
        approved_at: now - Duration::seconds(1),
        expires_at: now + Duration::minutes(5),
    };
    let gen_approval =
        ConsumedAiApproval::new(gen_grant.authorize(&gen_binding, now).expect("grant"), now);

    fx.resolver.set(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    let err = fx
        .runtime
        .execute_approved_prepared_mutation(
            &reference,
            prepared.clone(),
            &gen_approval,
            &gen_binding,
        )
        .await
        .expect_err("approved prepared mutation must fail closed on outage");
    assert!(
        matches!(err, AiError::ToolAuthorityUnavailable),
        "expected ToolAuthorityUnavailable for execute_approved_prepared_mutation, got {err:?}"
    );
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 1);

    fx.resolver
        .set(ResolverBehavior::Allow(fx.principal.clone()));
    let replay_err = fx
        .runtime
        .execute_approved_prepared_mutation(&reference, prepared, &gen_approval, &gen_binding)
        .await
        .expect_err("reusing consumed approval on prepared mutation must be forbidden");
    assert!(matches!(replay_err, AiError::Forbidden));
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn genuine_refusals_and_expired_errors_stay_denials_across_all_admission_paths() {
    let refusal_cases: [AuthErrorCase; 7] = [
        ("forbidden", || AuthError::Forbidden),
        ("unauthenticated", || AuthError::Unauthenticated),
        ("token_revoked", || AuthError::TokenRevoked),
        ("api_token_revoked", || AuthError::ApiTokenRevoked),
        ("user_disabled", || AuthError::UserDisabled),
        ("access_token_expired", || AuthError::AccessTokenExpired),
        ("api_token_expired", || AuthError::ApiTokenExpired),
    ];

    for (label, make_error) in refusal_cases {
        let fx = fixture(ResolverBehavior::Error(make_error));
        let reference = fx.principal.reference();

        // Execution without provenance
        let query_req = request_for(&fx.query_descriptor, &fx.scope, AiRunId::new(), "rec-deny");
        let err = fx
            .runtime
            .execute_tool(&reference, &fx.query_descriptor.id, query_req.clone())
            .await
            .expect_err("refusal must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed, got {err:?}"
        );

        // Execution with provenance
        let (_, provenance) = provenance_for(&fx.query_descriptor, &query_req, &fx.principal);
        let err = fx
            .runtime
            .execute_tool_with_provenance(
                &reference,
                &fx.query_descriptor.id,
                query_req.clone(),
                Some(provenance),
            )
            .await
            .expect_err("refusal with provenance must deny");
        assert!(
            matches!(
                err,
                AiError::ToolRejectedBeforeExecution(ref proof)
                    if proof.reason() == ToolPreExecutionRejectionReason::AuthenticationRequired
            ),
            "case {label}: expected AuthenticationRequired rejection, got {err:?}"
        );

        // Preauthorization
        let err = fx
            .runtime
            .preauthorize_tool(&reference, &fx.query_descriptor.id, &query_req)
            .await
            .expect_err("preauthorization must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed in preauthorize_tool, got {err:?}"
        );
        let err = fx
            .runtime
            .preauthorize_prepared_mutation(&reference, &fx.prepared_mutation)
            .await
            .expect_err("preauthorize_prepared_mutation must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed in preauthorize_prepared_mutation, got {err:?}"
        );

        // Approved execution without & with provenance
        let mut_req = request_for(
            &fx.approved_mutation_descriptor,
            &fx.scope,
            AiRunId::new(),
            "rec-deny-app",
        );
        let (approval, binding) = approval_for(
            AiSessionId::new(),
            &reference,
            &fx.approved_mutation_descriptor,
            &mut_req,
            "policy-v1",
            "auth-state-owner-subject",
        );
        let err = fx
            .runtime
            .execute_approved_tool(
                &reference,
                &fx.approved_mutation_descriptor.id,
                mut_req.clone(),
                &approval,
                &binding,
            )
            .await
            .expect_err("approved execution must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed in execute_approved_tool, got {err:?}"
        );

        let (session_id, provenance) =
            provenance_for(&fx.approved_mutation_descriptor, &mut_req, &fx.principal);
        let (approval, binding) = approval_for(
            session_id,
            &reference,
            &fx.approved_mutation_descriptor,
            &mut_req,
            "policy-v1",
            "auth-state-owner-subject",
        );
        let err = fx
            .runtime
            .execute_approved_tool_with_provenance(
                &reference,
                &fx.approved_mutation_descriptor.id,
                mut_req,
                &approval,
                &binding,
                Some(provenance),
            )
            .await
            .expect_err("approved execution with provenance must deny");
        assert!(
            matches!(
                err,
                AiError::ToolRejectedBeforeExecution(ref proof)
                    if proof.reason() == ToolPreExecutionRejectionReason::AuthenticationRequired
            ),
            "case {label}: expected AuthenticationRequired in approved execution with provenance, got {err:?}"
        );

        assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
        assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn expired_references_and_delegated_references_stay_denials_even_during_outage() {
    let fx = fixture(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));

    // Expired reference: refused BEFORE calling the unavailable host resolver.
    let expired_principal = live_user(
        "owner-subject",
        "tenant-1",
        OffsetDateTime::now_utc() - Duration::minutes(5),
    );
    let expired_ref = expired_principal.reference();

    // Delegated / narrowed stored references: refused BEFORE calling the unavailable host resolver.
    let mut references = vec![("expired_reference", expired_ref)];
    references.extend(crate::principal_projection::test_delegated_references(
        &fx.principal.reference(),
    ));

    for (label, bad_ref) in references {
        let query_req = request_for(&fx.query_descriptor, &fx.scope, AiRunId::new(), "rec-bad");
        let err = fx
            .runtime
            .execute_tool(&bad_ref, &fx.query_descriptor.id, query_req.clone())
            .await
            .expect_err("expired/delegated ref must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed, got {err:?}"
        );

        let (_, provenance) = provenance_for(&fx.query_descriptor, &query_req, &fx.principal);
        let err = fx
            .runtime
            .execute_tool_with_provenance(
                &bad_ref,
                &fx.query_descriptor.id,
                query_req.clone(),
                Some(provenance),
            )
            .await
            .expect_err("expired/delegated ref with provenance must deny");
        assert!(
            matches!(
                err,
                AiError::ToolRejectedBeforeExecution(ref proof)
                    if proof.reason() == ToolPreExecutionRejectionReason::AuthenticationRequired
            ),
            "case {label}: expected AuthenticationRequired rejection, got {err:?}"
        );

        let err = fx
            .runtime
            .preauthorize_tool(&bad_ref, &fx.query_descriptor.id, &query_req)
            .await
            .expect_err("expired/delegated preauth must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed in preauthorize_tool, got {err:?}"
        );

        let mut_req = request_for(
            &fx.approved_mutation_descriptor,
            &fx.scope,
            AiRunId::new(),
            "rec-bad-app",
        );
        let (approval, binding) = approval_for(
            AiSessionId::new(),
            &bad_ref,
            &fx.approved_mutation_descriptor,
            &mut_req,
            "policy-v1",
            "auth-state-owner-subject",
        );
        let err = fx
            .runtime
            .execute_approved_tool(
                &bad_ref,
                &fx.approved_mutation_descriptor.id,
                mut_req.clone(),
                &approval,
                &binding,
            )
            .await
            .expect_err("expired/delegated approved execution must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed in approved execution, got {err:?}"
        );

        let (session_id, provenance) =
            provenance_for(&fx.approved_mutation_descriptor, &mut_req, &fx.principal);
        let (approval, binding) = approval_for(
            session_id,
            &bad_ref,
            &fx.approved_mutation_descriptor,
            &mut_req,
            "policy-v1",
            "auth-state-owner-subject",
        );
        let err = fx
            .runtime
            .execute_approved_tool_with_provenance(
                &bad_ref,
                &fx.approved_mutation_descriptor.id,
                mut_req,
                &approval,
                &binding,
                Some(provenance),
            )
            .await
            .expect_err("expired/delegated approved execution with provenance must deny");
        assert!(
            matches!(
                err,
                AiError::ToolRejectedBeforeExecution(ref proof)
                    if proof.reason() == ToolPreExecutionRejectionReason::AuthenticationRequired
            ),
            "case {label}: expected AuthenticationRequired in approved execution with provenance, got {err:?}"
        );
    }

    // The host resolver was NEVER called for expired or delegated references.
    assert_eq!(fx.resolver.calls(), 0);
    assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn changed_bindings_and_stale_resolved_principals_stay_denials() {
    let base_principal = live_user(
        "owner-subject",
        "tenant-1",
        OffsetDateTime::now_utc() + Duration::hours(1),
    );
    let base_ref = base_principal.reference();

    // Case 1: resolver returns a ResolvedPrincipal with changed bindings (subject/tenant/audience/resource).
    let changed_principal = live_user(
        "different-subject",
        "tenant-2",
        OffsetDateTime::now_utc() + Duration::hours(1),
    );
    let changed_ref = changed_principal.reference();

    // Case 2: resolver returns a stale/expired ResolvedPrincipal whose principal deadline has passed.
    let stale_principal = live_user(
        "owner-subject",
        "tenant-1",
        OffsetDateTime::UNIX_EPOCH + Duration::days(2),
    );

    for (label, behavior, ref_to_pass) in [
        (
            "wrong_binding",
            ResolverBehavior::WrongReference(changed_principal, Box::new(changed_ref)),
            base_ref.clone(),
        ),
        (
            "stale_resolved_principal",
            ResolverBehavior::ExpiredResolved(stale_principal.clone()),
            {
                let mut r = stale_principal.reference();
                r.expires_at = None;
                r
            },
        ),
    ] {
        let fx = fixture(behavior);
        let query_req = request_for(&fx.query_descriptor, &fx.scope, AiRunId::new(), "rec-chg");
        let err = fx
            .runtime
            .execute_tool(&ref_to_pass, &fx.query_descriptor.id, query_req.clone())
            .await
            .expect_err("changed/stale principal must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed, got {err:?}"
        );

        let (_, provenance) = provenance_for(&fx.query_descriptor, &query_req, &fx.principal);
        let err = fx
            .runtime
            .execute_tool_with_provenance(
                &ref_to_pass,
                &fx.query_descriptor.id,
                query_req.clone(),
                Some(provenance),
            )
            .await
            .expect_err("changed/stale principal with provenance must deny");
        assert!(
            matches!(
                err,
                AiError::ToolRejectedBeforeExecution(ref proof)
                    if proof.reason() == ToolPreExecutionRejectionReason::AuthenticationRequired
            ),
            "case {label}: expected AuthenticationRequired rejection, got {err:?}"
        );

        let err = fx
            .runtime
            .preauthorize_tool(&ref_to_pass, &fx.query_descriptor.id, &query_req)
            .await
            .expect_err("changed/stale preauth must deny");
        assert!(
            matches!(err, AiError::ReauthorizationFailed),
            "case {label}: expected ReauthorizationFailed in preauthorize_tool, got {err:?}"
        );

        assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
        assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);
    }

    // Case 3: approved execution with changed binding during a resolver outage -> Forbidden, 0 resolver calls.
    let fx = fixture(ResolverBehavior::Error(|| {
        AuthError::AuthServiceUnavailable
    }));
    let mut_req = request_for(
        &fx.approved_mutation_descriptor,
        &fx.scope,
        AiRunId::new(),
        "rec-chg-app",
    );
    let (approval, binding) = approval_for(
        AiSessionId::new(),
        &base_ref,
        &fx.approved_mutation_descriptor,
        &mut_req,
        "policy-v1",
        "auth-state-owner-subject",
    );
    let mut other_principal_ref = base_ref.clone();
    other_principal_ref.subject = "other-subject".to_owned();
    let err = fx
        .runtime
        .execute_approved_tool(
            &other_principal_ref,
            &fx.approved_mutation_descriptor.id,
            mut_req,
            &approval,
            &binding,
        )
        .await
        .expect_err("changed approval principal binding must deny even during outage");
    assert!(matches!(err, AiError::Forbidden));
    assert_eq!(fx.resolver.calls(), 0);
    assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn transient_principal_errors_and_direct_bridge_preserve_authority_outage() {
    let transient_cases: [AuthErrorCase; 4] = [
        ("auth_service_unavailable", || {
            AuthError::AuthServiceUnavailable
        }),
        ("store", || AuthError::Store("pool timeout".to_owned())),
        ("auth_throttled", || AuthError::AuthThrottled {
            retry_after_seconds: 5,
        }),
        ("auth_locked", || AuthError::AuthLocked {
            retry_after_seconds: 10,
        }),
    ];

    for (label, make_error) in transient_cases {
        let fx = fixture(ResolverBehavior::Error(make_error));
        let reference = fx.principal.reference();
        let query_req = request_for(&fx.query_descriptor, &fx.scope, AiRunId::new(), "rec-tr");

        // Direct bridge execute without provenance -> AuthorityUnavailable
        let err = fx
            .runtime
            .tool_bridge
            .execute(&reference, &fx.query_descriptor, query_req.clone())
            .await
            .expect_err("bridge execute must fail closed on transient outage");
        assert!(
            matches!(err, ToolExecutionError::AuthorityUnavailable),
            "case {label}: expected AuthorityUnavailable from bridge.execute, got {err:?}"
        );

        // Direct bridge preauthorize -> AuthorityUnavailable
        let err = fx
            .runtime
            .tool_bridge
            .preauthorize(&reference, &fx.query_descriptor, &query_req)
            .await
            .expect_err("bridge preauthorize must fail closed on transient outage");
        assert!(
            matches!(err, ToolExecutionError::AuthorityUnavailable),
            "case {label}: expected AuthorityUnavailable from bridge.preauthorize, got {err:?}"
        );

        // Direct bridge execute_bound without provenance -> AuthorityUnavailable
        let mut_req = request_for(
            &fx.approved_mutation_descriptor,
            &fx.scope,
            AiRunId::new(),
            "rec-tr-app",
        );
        let err = fx
            .runtime
            .tool_bridge
            .execute_bound(
                &reference,
                &fx.approved_mutation_descriptor,
                mut_req.clone(),
                "policy-v1",
                "auth-state-owner-subject",
                None,
            )
            .await
            .expect_err("bridge execute_bound must fail closed on transient outage");
        assert!(
            matches!(err, ToolExecutionError::AuthorityUnavailable),
            "case {label}: expected AuthorityUnavailable from bridge.execute_bound, got {err:?}"
        );

        // Runtime execute_tool without provenance -> ToolAuthorityUnavailable
        let err = fx
            .runtime
            .execute_tool(&reference, &fx.query_descriptor.id, query_req)
            .await
            .expect_err("runtime execute_tool must fail closed on transient outage");
        assert!(
            matches!(err, AiError::ToolAuthorityUnavailable),
            "case {label}: expected ToolAuthorityUnavailable from execute_tool, got {err:?}"
        );

        assert_eq!(fx.policy.calls.load(Ordering::SeqCst), 0);
        assert_eq!(fx.context_factory.calls.load(Ordering::SeqCst), 0);
        assert_eq!(fx.executor.calls.load(Ordering::SeqCst), 0);
    }
}
