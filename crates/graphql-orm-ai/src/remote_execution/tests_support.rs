use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    GraphqlEntitySemanticMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog, GraphqlSemanticClassification,
    GraphqlSemanticExport, GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use time::OffsetDateTime;
use uuid::Uuid;

use super::validation::canonical_json_hash;
use super::{
    AiRemoteGraphqlAuthority, AiRemoteGraphqlAuthorityIssuer, AiRemoteGraphqlCapabilityBinding,
    AiRemoteGraphqlCapabilityKind, AiRemoteGraphqlDelegationRequest, AiRemoteGraphqlTransport,
};
use crate::{
    AiGraphqlQueryCapabilityCatalog, AiGraphqlQueryCapabilityLimits,
    AiRegisteredToolExecutionBinding, AiRunId, AiScope, AiToolAuthorizationDecision,
    AiToolAuthorizationPolicy, AiToolCallId, AiToolDescriptor, AiToolId, AiToolOperationKind,
    GraphqlExecutionTarget, GraphqlExecutionTargetClass, GraphqlExecutionTargetId,
    GraphqlInvocationContext, GraphqlOperationContract, ToolExecutionError, ToolGraphqlRequest,
    ToolGraphqlResponse,
};

pub(super) struct Resolver {
    pub(super) principal: AuthPrincipal,
    pub(super) now: OffsetDateTime,
}

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.now)
    }
}

pub(super) struct RevocableResolver {
    pub(super) principal: AuthPrincipal,
    pub(super) now: OffsetDateTime,
    pub(super) revoked: Arc<AtomicBool>,
}

#[async_trait]
impl CurrentPrincipalResolver for RevocableResolver {
    async fn resolve(
        &self,
        reference: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        if self.revoked.load(Ordering::SeqCst) {
            return Err(agql_auth::AuthError::Forbidden);
        }
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.now)
    }
}

pub(super) struct AllowTools;

#[async_trait]
impl AiToolAuthorizationPolicy for AllowTools {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        _variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision {
        AiToolAuthorizationDecision::allow("remote_test", "policy-v1", "state-v1")
    }
}

pub(super) struct Issuer {
    pub(super) calls: AtomicUsize,
    pub(super) request_hooks: AtomicUsize,
    pub(super) hashes: Mutex<Vec<String>>,
    pub(super) bindings: Mutex<Vec<AiRemoteGraphqlCapabilityBinding>>,
}

#[async_trait]
impl AiRemoteGraphqlAuthorityIssuer for Issuer {
    async fn issue_for_request(
        &self,
        principal: &ResolvedPrincipal,
        delegation: &AiRemoteGraphqlDelegationRequest,
        request: &ToolGraphqlRequest,
    ) -> Result<AiRemoteGraphqlAuthority, ToolExecutionError> {
        assert_eq!(
            delegation.argument_hash(),
            canonical_json_hash(&request.variables)?
        );
        assert_eq!(
            delegation.operation_document_hash(),
            crate::stable_graphql_document_hash(&request.document)
        );
        assert_eq!(delegation.operation_name(), request.operation_name);
        self.request_hooks.fetch_add(1, Ordering::SeqCst);
        self.issue(principal, delegation).await
    }

    async fn issue(
        &self,
        _principal: &ResolvedPrincipal,
        request: &AiRemoteGraphqlDelegationRequest,
    ) -> Result<AiRemoteGraphqlAuthority, ToolExecutionError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.hashes
            .lock()
            .expect("issuer hashes should lock")
            .push(request.stable_hash());
        self.bindings
            .lock()
            .expect("issuer bindings should lock")
            .push(request.capability_binding().clone());
        AiRemoteGraphqlAuthority::for_request(
            request,
            SecretString::from("ephemeral-test-authority".to_owned()),
        )
    }
}

pub(super) struct Transport {
    pub(super) calls: AtomicUsize,
}

pub(super) struct IssuerCrossingFreshnessBoundary {
    pub(super) clock: Arc<FixedClock>,
}

#[async_trait]
impl AiRemoteGraphqlAuthorityIssuer for IssuerCrossingFreshnessBoundary {
    async fn issue(
        &self,
        _principal: &ResolvedPrincipal,
        request: &AiRemoteGraphqlDelegationRequest,
    ) -> Result<AiRemoteGraphqlAuthority, ToolExecutionError> {
        self.clock.advance_seconds(10);
        AiRemoteGraphqlAuthority::for_request(
            request,
            SecretString::from("already-expired-authority".to_owned()),
        )
    }
}

#[async_trait]
impl AiRemoteGraphqlTransport for Transport {
    async fn execute(
        &self,
        target: &GraphqlExecutionTarget,
        authority: &AiRemoteGraphqlAuthority,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        assert_eq!(target.id.as_str(), "private-router");
        assert_eq!(
            authority.credential().expose_secret(),
            if authority.request().capability_binding().kind()
                == AiRemoteGraphqlCapabilityKind::GeneratedQuery
            {
                "exact-generated-authority"
            } else {
                "ephemeral-test-authority"
            }
        );
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolGraphqlResponse {
            data: json!({"recordId": request.variables.get("recordId")}),
            error_codes: Vec::new(),
            application_audit_ref: Some("remote-audit-1".to_owned()),
        })
    }
}

pub(super) fn fixture() -> (
    AuthPrincipal,
    GraphqlExecutionTarget,
    AiToolDescriptor,
    ToolGraphqlRequest,
    Arc<Issuer>,
    Arc<Transport>,
    Arc<FixedClock>,
) {
    let now =
        OffsetDateTime::from_unix_timestamp(2_000_000_000).expect("test time should validate");
    let principal = AuthPrincipal::from(
        AuthUser::new("remote-user".to_owned(), Uuid::new_v4())
            .with_roles(vec!["reader".to_owned()])
            .with_scopes(vec!["records:read".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-1".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    let target_id =
        GraphqlExecutionTargetId::parse("private-router").expect("target ID should parse");
    let target = GraphqlExecutionTarget {
        id: target_id.clone(),
        class: GraphqlExecutionTargetClass::PrivateRouted,
        audience: Some("private-graphql".to_owned()),
        resource_type: Some("tenant".to_owned()),
        resource_id: Some("tenant-1".to_owned()),
        schema_fingerprint: "schema-v1".to_owned(),
    };
    let document = "query ReadRecord($recordId: ID!) { record(id: $recordId) { recordId } }";
    let contract = GraphqlOperationContract::new(
        target_id,
        "schema-v1",
        "ReadRecord",
        document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("contract should validate");
    let descriptor = AiToolDescriptor::new(
        "records.remote_read",
        "Read one record through a private router",
        AiToolOperationKind::Query,
        document,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"recordId": {"type": "string"}},
            "required": ["recordId"],
            "additionalProperties": false
        }),
    )
    .expect("descriptor should validate")
    .with_result_projection("projection-v1")
    .with_graphql_contract(contract.clone());
    let request = ToolGraphqlRequest {
        document: document.to_owned(),
        operation_name: "ReadRecord".to_owned(),
        contract,
        variables: json!({"recordId": "54"}),
        invocation: GraphqlInvocationContext {
            run_id: AiRunId::new(),
            tool_call_id: AiToolCallId::new(),
            scope: AiScope::new("tenant", "tenant-1").with_tenant_id("tenant-1"),
            correlation_id: "remote-correlation".to_owned(),
            causation_id: "remote-causation".to_owned(),
            delegation_reference: Some("grant-reference-1".to_owned()),
            idempotency_key: Some("remote-idempotency-1".to_owned()),
        },
    };
    (
        principal,
        target,
        descriptor,
        request,
        Arc::new(Issuer {
            calls: AtomicUsize::new(0),
            request_hooks: AtomicUsize::new(0),
            hashes: Mutex::new(Vec::new()),
            bindings: Mutex::new(Vec::new()),
        }),
        Arc::new(Transport {
            calls: AtomicUsize::new(0),
        }),
        Arc::new(FixedClock::new(now)),
    )
}

pub(super) fn static_binding(
    descriptor: &AiToolDescriptor,
    request: &ToolGraphqlRequest,
) -> AiRegisteredToolExecutionBinding {
    AiRegisteredToolExecutionBinding::static_operation(descriptor, request)
        .expect("static test binding should validate")
}

const GENERATED_QUERY_SDL: &str = r#"
    schema { query: Query }
    type Query { GeneratedRecord(recordId: ID!): Record! }
    type Record { recordId: ID!, subject: String! }
"#;

pub(super) fn generated_query_catalog() -> (GraphqlSemanticCatalog, AiGraphqlQueryCapabilityCatalog)
{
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
        GraphqlOperationKind::Query,
        "GeneratedRecord",
        "Read one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "recordId".to_owned(),
            description: "Reviewed record identifier.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test query semantics should validate");
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        [operation],
    )
    .expect("test query catalogue should validate");
    let catalog = AiGraphqlQueryCapabilityCatalog::compile(
        "generated-read",
        GraphqlExecutionTargetId::parse("private-router")
            .expect("generated read target should validate"),
        GENERATED_QUERY_SDL,
        &semantics,
        AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("generated query capabilities should compile");
    (semantics, catalog)
}

pub(super) struct ExactGeneratedIssuer {
    pub(super) expected_capability_id: AiToolId,
    pub(super) expected_capability_fingerprint: String,
    pub(super) expected_root: String,
    pub(super) calls: AtomicUsize,
}

#[async_trait]
impl AiRemoteGraphqlAuthorityIssuer for ExactGeneratedIssuer {
    async fn issue(
        &self,
        _principal: &ResolvedPrincipal,
        request: &AiRemoteGraphqlDelegationRequest,
    ) -> Result<AiRemoteGraphqlAuthority, ToolExecutionError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let binding = request.capability_binding();
        if binding.kind() != AiRemoteGraphqlCapabilityKind::GeneratedQuery
            || binding.capability_id() != &self.expected_capability_id
            || binding.capability_fingerprint() != self.expected_capability_fingerprint
            || binding.generated_target_id() != Some(request.target_id())
            || binding.generated_finished_schema_fingerprint() != Some(request.schema_fingerprint())
            || binding.generated_root_field() != Some(self.expected_root.as_str())
            || binding.operation_kind() != AiToolOperationKind::Query
        {
            return Err(ToolExecutionError::Authorization);
        }
        AiRemoteGraphqlAuthority::for_request(
            request,
            SecretString::from("exact-generated-authority".to_owned()),
        )
    }
}
