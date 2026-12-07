//! Runtime authorization, execution, and provider coordination contracts.

#![cfg(feature = "sqlite")]

use std::collections::BTreeSet;
use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, PrincipalReference,
    ResolvedPrincipal, SessionContext, SystemClock,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::prelude::{Database, SqliteBackend};
use graphql_orm_ai::*;
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

fn principal(scopes: &[&str]) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new("user-1".to_owned(), Uuid::from_u128(1))
            .with_scopes(scopes.iter().copied())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-1".to_owned()),
                resource_type: Some("project".to_owned()),
                resource_id: Some("project-1".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

struct Resolver(AuthPrincipal);

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(
            reference.clone(),
            self.0.clone(),
            OffsetDateTime::UNIX_EPOCH,
        )
    }
}

struct ContextFactory;

#[async_trait]
impl GraphqlRequestContextFactory for ContextFactory {
    async fn build(
        &self,
        principal: &ResolvedPrincipal,
        _target: &GraphqlExecutionTarget,
        _request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError> {
        Ok(GraphqlRequestContext::new(
            principal.principal().scopes().to_vec(),
        ))
    }
}

struct Executor;

#[async_trait]
impl AuthenticatedGraphqlExecutor for Executor {
    async fn execute(
        &self,
        context: GraphqlRequestContext,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        if request
            .variables
            .get("rejectAuthorization")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return Err(ToolExecutionError::Authorization);
        }
        if request
            .variables
            .get("rejectReauthorization")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return Err(ToolExecutionError::Reauthorization);
        }
        if request
            .variables
            .get("rejectOversizedResult")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return Err(ToolExecutionError::ResultBudgetExceeded);
        }
        let scopes = context
            .downcast_ref::<Vec<String>>()
            .ok_or(ToolExecutionError::RequestContext)?;
        let data = if request
            .variables
            .get("emitUnknown")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            json!({"scopes": scopes, "credential": "must-not-escape"})
        } else if request
            .variables
            .get("emitOversizedResult")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            json!({"scopes": ["x".repeat(65 * 1024)]})
        } else if request
            .variables
            .get("emitTooManyItems")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            json!({"scopes": vec!["bounded"; 33]})
        } else {
            json!({"scopes": scopes})
        };
        Ok(ToolGraphqlResponse {
            data,
            error_codes: vec![],
            application_audit_ref: Some("audit-1".to_owned()),
        })
    }
}

struct AllowEgress;

struct AllowAccess;

struct AllowTools;

struct ProtectionPolicy;

#[async_trait]
impl AiContentProtectionPolicyResolver for ProtectionPolicy {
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

#[async_trait]
impl AiAccessPolicy for AllowAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "test-1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "test-1")
    }
}

#[async_trait]
impl AiToolAuthorizationPolicy for AllowTools {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision {
        if variables
            .get("incompleteAuthorization")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            return AiToolAuthorizationDecision::allow("", "", "");
        }
        AiToolAuthorizationDecision::allow(
            "test",
            "tool-policy-v1",
            format!("auth-state:{}", principal.principal().subject()),
        )
    }
}

#[async_trait]
impl AiEgressPolicy for AllowEgress {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        manifest: &AiEgressManifest,
    ) -> AiEgressDecision {
        AiEgressDecision::allow(manifest, "scope-policy-1", principal.principal().subject())
    }
}

fn runtime() -> AiRuntime {
    runtime_with_policy(Arc::new(AllowTools))
}

fn runtime_with_policy(policy: Arc<dyn AiToolAuthorizationPolicy>) -> AiRuntime {
    runtime_with_operation(
        policy,
        AiToolOperationKind::Query,
        ToolMaturity::ReadOnly,
        AiToolRisk::ReadOnly,
        AiApprovalRule::None,
    )
}

const STATIC_TOOL_SDL: &str = r#"
type Query { current: Current! }
type Mutation { current: Current! }
type Current { scopes: [String!]! }
"#;

fn runtime_with_operation(
    policy: Arc<dyn AiToolAuthorizationPolicy>,
    kind: AiToolOperationKind,
    maturity: ToolMaturity,
    risk: AiToolRisk,
    approval: AiApprovalRule,
) -> AiRuntime {
    runtime_with_target_schema(policy, kind, maturity, risk, approval, STATIC_TOOL_SDL)
        .expect("runtime configuration should validate")
}

#[test]
fn runtime_refuses_stale_tool_sdl_before_it_can_offer_tools() {
    // The tool was compiled against STATIC_TOOL_SDL before the mounted
    // schema changed. Its contract still matches the old SDL at registration.
    let active_sdl = STATIC_TOOL_SDL.replace(
        "type Mutation { current:",
        "type Mutation { current(proof: String @transientInput):",
    );
    let runtime = runtime_with_target_schema(
        Arc::new(AllowTools),
        AiToolOperationKind::Query,
        ToolMaturity::ReadOnly,
        AiToolRisk::ReadOnly,
        AiApprovalRule::None,
        &active_sdl,
    );
    assert!(matches!(
        runtime,
        Err(AiError::InvalidConfiguration(message))
            if message == "GraphQL tool schema binding does not match its active target"
    ));
}

#[test]
fn runtime_refuses_stale_typed_catalog_before_it_can_offer_tools() {
    use graphql_orm::graphql::orm::{
        GraphqlOperationCatalog, GraphqlOperationKind, GraphqlSemanticCatalog,
        GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticOperationDescriptor,
        GraphqlSemanticResultDisclosure, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
    };

    let old_sdl = "type Query { current: String! }";
    let active_sdl = "type Query { current: String! version: Int! }";
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [],
        &GraphqlOperationCatalog::compose([]),
        [GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "current",
            "Read the current record.",
            vec![],
            GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false),
            true,
        )
        .unwrap()
        .with_result_disclosure(GraphqlSemanticResultDisclosure::new(
            GraphqlSemanticClassification::Public,
            GraphqlSemanticExport::Exportable,
        ))
        .unwrap()],
    )
    .unwrap();
    let typed = AiGraphqlQueryCapabilityCatalog::compile(
        "records",
        GraphqlExecutionTargetId::parse("local-app").unwrap(),
        old_sdl,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .unwrap();
    let capability = typed.capabilities().next().unwrap();
    let mut catalog = AiToolCatalog::new();
    catalog.register_query_capability_catalog(&typed).unwrap();

    runtime_with_catalog(
        Arc::new(AllowTools),
        AiToolOperationKind::Query,
        old_sdl,
        catalog.clone(),
    )
    .expect("a matching typed catalog should start");
    let result = runtime_with_catalog(
        Arc::new(AllowTools),
        AiToolOperationKind::Query,
        active_sdl,
        catalog,
    );
    assert!(matches!(
        result,
        Err(AiError::InvalidConfiguration(message))
            if message.contains(capability.id().as_str())
                && !message.contains(active_sdl)
                && !message.contains(typed.finished_schema_fingerprint())
    ));
}

fn runtime_with_target_schema(
    policy: Arc<dyn AiToolAuthorizationPolicy>,
    kind: AiToolOperationKind,
    maturity: ToolMaturity,
    risk: AiToolRisk,
    approval: AiApprovalRule,
    active_sdl: &str,
) -> Result<AiRuntime, AiError> {
    let document = match kind {
        AiToolOperationKind::Query => "query Current { current { scopes } }",
        AiToolOperationKind::Mutation => "mutation Current { current { scopes } }",
        _ => unreachable!("this fixture supports queries and mutations"),
    };
    let disclosure = AiDisclosureSchema::new(
        "current-v1",
        AiDisclosureShape::object(
            AiDisclosureRule::exportable(DataClassification::Internal),
            [(
                "scopes".to_owned(),
                AiDisclosureShape::list(
                    AiDisclosureRule::exportable(DataClassification::Internal),
                    32,
                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                        DataClassification::Internal,
                    )),
                ),
            )],
        ),
    )
    .expect("disclosure schema should validate");
    let contract = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("local-app").expect("target ID"),
        finished_schema_fingerprint(STATIC_TOOL_SDL),
        "Current",
        document,
        "projection-v1",
        disclosure.fingerprint().to_owned(),
    )
    .expect("contract should validate");
    let descriptor = AiToolDescriptor::new(
        "records.current",
        "Read the current principal's visible records",
        kind,
        document,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "emitUnknown": { "type": "boolean" },
                "emitOversizedResult": { "type": "boolean" },
                "emitTooManyItems": { "type": "boolean" },
                "rejectAuthorization": { "type": "boolean" },
                "rejectOversizedResult": { "type": "boolean" },
                "rejectReauthorization": { "type": "boolean" },
                "incompleteAuthorization": { "type": "boolean" }
            },
            "additionalProperties": false
        }),
    )
    .expect("descriptor should validate")
    .with_maturity(maturity)
    .with_risk(risk, approval)
    .with_result_projection("projection-v1")
    .with_graphql_contract(contract);
    let mut tool_catalog = AiToolCatalog::new();
    tool_catalog
        .register_with_disclosure(STATIC_TOOL_SDL, descriptor, disclosure)
        .expect("tool should register");
    runtime_with_catalog(policy, kind, active_sdl, tool_catalog)
}

fn runtime_with_catalog(
    policy: Arc<dyn AiToolAuthorizationPolicy>,
    kind: AiToolOperationKind,
    active_sdl: &str,
    tool_catalog: AiToolCatalog,
) -> Result<AiRuntime, AiError> {
    let mut targets = GraphqlExecutionTargetRegistry::new();
    targets
        .register(GraphqlExecutionTarget {
            id: GraphqlExecutionTargetId::parse("local-app").expect("target ID"),
            class: GraphqlExecutionTargetClass::Local,
            audience: None,
            resource_type: None,
            resource_id: None,
            schema_fingerprint: finished_schema_fingerprint(active_sdl),
        })
        .expect("target should register");
    AiRuntime::builder()
        .principal_resolver(Arc::new(Resolver(principal(&["records:read"]))))
        .access_policy(Arc::new(AllowAccess))
        .tool_authorization_policy(policy)
        .request_context_factory(Arc::new(ContextFactory))
        .graphql_executor(Arc::new(Executor))
        .graphql_targets(targets)
        .egress_policy(Arc::new(AllowEgress))
        .deployment_egress(AiDeploymentEgressBoundary {
            allowed_destination_trust: BTreeSet::from([AiDestinationTrust::ManagedProvider]),
            allowed_capabilities: BTreeSet::from([AiEgressCapability::ModelInference]),
            maximum_classification: DataClassification::Internal,
            maximum_bytes: 1_000,
            maximum_attachments: 0,
        })
        .maximum_tool_maturity(if kind == AiToolOperationKind::Mutation {
            ToolMaturity::AutonomousWrite
        } else {
            ToolMaturity::ProposalOnly
        })
        .tool_catalog(tool_catalog)
        .secret_store(Arc::new(EnvironmentSecretStore::new()))
        .content_protection_policy_resolver(Arc::new(ProtectionPolicy))
        .content_protector(Arc::new(DatabaseManagedContentProtector))
        .build()
}

fn current_request(runtime: &AiRuntime, variables: serde_json::Value) -> ToolGraphqlRequest {
    let descriptor = runtime
        .tool_catalog()
        .descriptor(&AiToolId::parse("records.current").unwrap())
        .unwrap();
    let document = descriptor.document.as_str();
    ToolGraphqlRequest {
        document: document.to_owned(),
        operation_name: "Current".to_owned(),
        contract: GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("local-app").expect("target ID"),
            finished_schema_fingerprint(STATIC_TOOL_SDL),
            "Current",
            document,
            "projection-v1",
            runtime
                .tool_catalog()
                .disclosure_schema(
                    &AiToolId::parse("records.current").expect("tool ID should validate"),
                )
                .expect("disclosure schema should be registered")
                .fingerprint()
                .to_owned(),
        )
        .expect("contract should validate"),
        variables,
        invocation: GraphqlInvocationContext {
            run_id: AiRunId::new(),
            tool_call_id: AiToolCallId::new(),
            scope: AiScope::new("project", "project-1"),
            correlation_id: "correlation-1".to_owned(),
            causation_id: "command-1".to_owned(),
            delegation_reference: None,
            idempotency_key: None,
        },
    }
}

/// The store this test runtime's workers would use. Every proof that opens
/// the runtime below is minted from it.
async fn runtime_store() -> OrmAiRuntimeRecoveryService {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-runtime-contracts-v1",
            "AI runtime contract test",
            AiSchemaModule.entities(),
        )
        .await
        .expect("AI schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema should apply");
    OrmAiRuntimeRecoveryService::new(database, Arc::new(SystemClock))
}

async fn open_runtime(runtime: &AiRuntime) -> OrmAiRuntimeRecoveryService {
    let store = runtime_store().await;
    store
        .open_start_gate(runtime.start_gate())
        .await
        .expect("the runtime store's first live epoch should open the runtime");
    store
}

#[tokio::test]
async fn runtime_is_closed_until_matching_readiness_evidence() {
    let runtime = runtime();
    let principal_reference = principal(&["stale:scope"]).reference();
    let request = current_request(&runtime, json!({}));

    assert!(matches!(
        runtime
            .execute_tool(
                &principal_reference,
                &AiToolId::parse("records.current").expect("tool ID"),
                request.clone(),
            )
            .await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(!runtime.start_gate().is_ready());
    assert_eq!(runtime.start_gate().epoch_id(), None);

    let store = runtime_store().await;
    let first = store
        .readiness_proof()
        .await
        .expect("a new store should record its first live epoch");
    let restarted = store
        .readiness_proof()
        .await
        .expect("a live epoch should reopen without a new transition");
    assert_eq!(first.epoch_id(), restarted.epoch_id());
    runtime
        .start_gate()
        .open(&restarted)
        .expect("a crate-minted proof should open runtime");
    assert_eq!(runtime.start_gate().epoch_id(), Some(first.epoch_id()));
    let response = runtime
        .execute_tool(
            &principal_reference,
            &AiToolId::parse("records.current").expect("tool ID"),
            request,
        )
        .await
        .expect("ready runtime should execute through the bridge");

    assert_eq!(
        response.response().data,
        json!({"scopes": ["records:read"]})
    );
    assert_eq!(
        response.response().application_audit_ref.as_deref(),
        Some("audit-1")
    );
    assert_eq!(response.policy_version(), "tool-policy-v1");
    assert_eq!(
        response.disclosure().maximum_classification,
        DataClassification::Internal
    );
}

#[tokio::test]
async fn runtime_rejects_invalid_arguments_and_non_disclosed_resolver_fields() {
    let runtime = runtime();
    let _store = open_runtime(&runtime).await;
    let principal_reference = principal(&["records:read"]).reference();
    let tool_id = AiToolId::parse("records.current").expect("tool ID");

    assert!(matches!(
        runtime
            .execute_tool(
                &principal_reference,
                &tool_id,
                current_request(&runtime, json!({"unknown": true})),
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        runtime
            .execute_tool(
                &principal_reference,
                &tool_id,
                current_request(&runtime, json!({"emitUnknown": true})),
            )
            .await,
        Err(AiError::ToolExecutionFailed)
    ));
    assert!(matches!(
        runtime
            .execute_tool(
                &principal_reference,
                &tool_id,
                current_request(&runtime, json!({"incompleteAuthorization": true})),
            )
            .await,
        Err(AiError::Forbidden)
    ));

    let mut stale_schema = current_request(&runtime, json!({}));
    stale_schema.contract.schema_fingerprint = "schema-v2".to_owned();
    assert!(matches!(
        runtime
            .execute_tool(&principal_reference, &tool_id, stale_schema)
            .await,
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn runtime_preserves_result_budget_failures_from_transport_and_descriptor_limits() {
    let runtime = runtime();
    let _store = open_runtime(&runtime).await;
    let principal_reference = principal(&["records:read"]).reference();
    let tool_id = AiToolId::parse("records.current").expect("tool ID");

    for variables in [
        json!({"rejectOversizedResult": true}),
        json!({"emitOversizedResult": true}),
        json!({"emitTooManyItems": true}),
    ] {
        assert!(matches!(
            runtime
                .execute_tool(
                    &principal_reference,
                    &tool_id,
                    current_request(&runtime, variables),
                )
                .await,
            Err(AiError::ResultBudgetExceeded)
        ));
    }
}

#[tokio::test]
async fn runtime_preserves_authorization_and_reauthorization_failures() {
    let runtime = runtime();
    let _store = open_runtime(&runtime).await;
    let principal_reference = principal(&["records:read"]).reference();
    let tool_id = AiToolId::parse("records.current").expect("tool ID");

    assert!(matches!(
        runtime
            .execute_tool(
                &principal_reference,
                &tool_id,
                current_request(&runtime, json!({"rejectAuthorization": true})),
            )
            .await,
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        runtime
            .execute_tool(
                &principal_reference,
                &tool_id,
                current_request(&runtime, json!({"rejectReauthorization": true})),
            )
            .await,
        Err(AiError::ReauthorizationFailed)
    ));
}

#[test]
fn runtime_builder_requires_every_security_boundary() {
    let result = AiRuntime::builder().build();
    assert!(matches!(result, Err(AiError::InvalidConfiguration(_))));
}

struct InvocationPolicy {
    run_id: AiRunId,
    observed: std::sync::Mutex<Vec<ToolGraphqlRequest>>,
}

#[async_trait]
impl AiToolAuthorizationPolicy for InvocationPolicy {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        _variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision {
        AiToolAuthorizationDecision::deny("missing_invocation", "test-1")
    }

    async fn authorize_request(
        &self,
        principal: &ResolvedPrincipal,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> AiToolAuthorizationDecision {
        assert_eq!(principal.principal().scopes(), &["records:read".to_owned()]);
        assert_eq!(descriptor.id.as_str(), "records.current");
        self.observed.lock().unwrap().push(request.clone());
        if request.invocation.run_id == self.run_id {
            AiToolAuthorizationDecision::allow("current_invocation", "test-1", "exact-authority")
        } else {
            AiToolAuthorizationDecision::deny("invocation_denied", "test-1")
        }
    }
}

#[tokio::test]
async fn current_invocation_policy_receives_exact_request_and_cannot_authorize_another_run() {
    let run_id = AiRunId::new();
    let policy = Arc::new(InvocationPolicy {
        run_id,
        observed: std::sync::Mutex::new(vec![]),
    });
    let runtime = runtime_with_policy(policy.clone());
    let _store = open_runtime(&runtime).await;
    let reference = principal(&["stale:scope"]).reference();
    let id = AiToolId::parse("records.current").unwrap();
    let mut request = current_request(&runtime, json!({}));
    request.invocation.run_id = run_id;
    let response = runtime
        .execute_tool(&reference, &id, request.clone())
        .await
        .unwrap();
    assert_eq!(
        response.response().data,
        json!({"scopes": ["records:read"]})
    );
    let mut other = request.clone();
    other.invocation.run_id = AiRunId::new();
    assert!(matches!(
        runtime.execute_tool(&reference, &id, other.clone()).await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(*policy.observed.lock().unwrap(), vec![request, other]);
}

#[tokio::test]
async fn unapproved_dispatch_refuses_incoherent_mutations() {
    for (maturity, risk) in [
        (ToolMaturity::ReadOnly, AiToolRisk::ReadOnly),
        (ToolMaturity::SupervisedWrite, AiToolRisk::HighImpact),
        (ToolMaturity::AutonomousWrite, AiToolRisk::HighImpact),
        (ToolMaturity::AutonomousWrite, AiToolRisk::ReadOnly),
        (ToolMaturity::ProposalOnly, AiToolRisk::NonIdempotentWrite),
    ] {
        let runtime = runtime_with_operation(
            Arc::new(AllowTools),
            AiToolOperationKind::Mutation,
            maturity,
            risk,
            AiApprovalRule::None,
        );
        let _store = open_runtime(&runtime).await;
        let result = runtime
            .execute_tool(
                &principal(&["stale:scope"]).reference(),
                &AiToolId::parse("records.current").unwrap(),
                current_request(&runtime, json!({})),
            )
            .await;
        assert!(
            matches!(result, Err(AiError::Forbidden)),
            "incoherent mutation reached dispatch: {result:?}"
        );
    }
}

#[tokio::test]
async fn unapproved_dispatch_preserves_classified_automatic_mutations() {
    let runtime = runtime_with_operation(
        Arc::new(AllowTools),
        AiToolOperationKind::Mutation,
        ToolMaturity::AutonomousWrite,
        AiToolRisk::LowRiskWrite,
        AiApprovalRule::None,
    );
    let _store = open_runtime(&runtime).await;
    runtime
        .execute_tool(
            &principal(&["stale:scope"]).reference(),
            &AiToolId::parse("records.current").unwrap(),
            current_request(&runtime, json!({})),
        )
        .await
        .expect("classified automatic mutations retain the current host authorization path");
}
