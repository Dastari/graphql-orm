//! An authority service that gives no answer is an outage, not a denial.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use agql_auth::{Clock, ResolvedPrincipal};
use async_trait::async_trait;
use time::Duration;

use super::tests_support::{AllowTools, Issuer, Resolver, fixture};
use super::{
    AiRemoteAuthenticatedGraphqlAdapter, AiRemoteGraphqlAuthority, AiRemoteGraphqlAuthorityIssuer,
    AiRemoteGraphqlDelegationRequest, AiRemoteGraphqlExecutionLimits,
    AiRemoteGraphqlOperationPolicy, AiRemoteGraphqlTransport,
};
use crate::{
    AiApplicationToolFailureCode, AiApplicationToolFailureEnvelope, AiError, AiRuntime,
    AiToolDescriptor, AiToolOperationKind, AuthenticatedToolBridge, GraphqlExecutionTarget,
    GraphqlExecutionTargetRegistry, GraphqlOperationContract, ToolExecutionError,
    ToolGraphqlRequest, ToolGraphqlResponse,
};

/// Issuer whose authority service gives no answer while `outage` is set.
struct OutageIssuer {
    outage: AtomicBool,
    attempts: AtomicUsize,
    inner: Arc<Issuer>,
}

#[async_trait]
impl AiRemoteGraphqlAuthorityIssuer for OutageIssuer {
    async fn issue(
        &self,
        principal: &ResolvedPrincipal,
        request: &AiRemoteGraphqlDelegationRequest,
    ) -> Result<AiRemoteGraphqlAuthority, ToolExecutionError> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.outage.load(Ordering::SeqCst) {
            return Err(ToolExecutionError::AuthorityUnavailable);
        }
        self.inner.issue(principal, request).await
    }
}

/// Transport that claims an authority outage after it was invoked.
struct OutageTransport(AtomicUsize);

#[async_trait]
impl AiRemoteGraphqlTransport for OutageTransport {
    async fn execute(
        &self,
        _: &GraphqlExecutionTarget,
        _: &AiRemoteGraphqlAuthority,
        _: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(ToolExecutionError::AuthorityUnavailable)
    }
}

fn into_mutation(
    target: &GraphqlExecutionTarget,
    descriptor: &AiToolDescriptor,
    request: &mut ToolGraphqlRequest,
) -> AiToolDescriptor {
    request.document = request.document.replacen("query ", "mutation ", 1);
    request.contract = GraphqlOperationContract::new(
        target.id.clone(),
        target.schema_fingerprint.clone(),
        &request.operation_name,
        &request.document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("mutation contract");
    AiToolDescriptor::new(
        "records.change",
        "Change one reviewed record",
        AiToolOperationKind::Mutation,
        &request.document,
        descriptor.argument_schema.clone(),
    )
    .expect("mutation descriptor")
    .with_result_projection("projection-v1")
    .with_graphql_contract(request.contract.clone())
}

fn bridge(
    principal: &agql_auth::AuthPrincipal,
    target: GraphqlExecutionTarget,
    adapter: Arc<AiRemoteAuthenticatedGraphqlAdapter>,
    now: time::OffsetDateTime,
) -> AuthenticatedToolBridge {
    let mut targets = GraphqlExecutionTargetRegistry::new();
    targets.register(target).expect("target");
    AuthenticatedToolBridge::new(
        Arc::new(Resolver {
            principal: principal.clone(),
            now,
        }),
        Arc::new(AllowTools),
        adapter.clone(),
        adapter,
        targets,
    )
}

#[tokio::test]
async fn unanswered_issuance_never_reaches_transport_and_is_reported_as_retryable() {
    let (principal, target, descriptor, mut request, issuer, transport, clock) = fixture();
    let descriptor = into_mutation(&target, &descriptor, &mut request);
    let issuer = Arc::new(OutageIssuer {
        outage: AtomicBool::new(true),
        attempts: AtomicUsize::new(0),
        inner: issuer,
    });
    let adapter = Arc::new(
        AiRemoteAuthenticatedGraphqlAdapter::new(
            issuer.clone(),
            transport.clone(),
            clock.clone(),
            AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
                .expect("limits"),
        )
        .with_operation_policy(AiRemoteGraphqlOperationPolicy::RegisteredQueriesAndMutations),
    );
    let bridge = bridge(&principal, target, adapter, clock.now());
    let error = bridge
        .execute(&principal.reference(), &descriptor, request.clone())
        .await
        .expect_err("an unanswered issuer must fail closed");
    assert!(matches!(error, ToolExecutionError::AuthorityUnavailable));
    assert_eq!(issuer.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);

    // The caller and the model see a retryable outage, never a denial or a
    // generic execution failure, and no internal authority detail.
    let error = AiRuntime::map_tool_execution_error(error);
    assert!(matches!(error, AiError::ToolAuthorityUnavailable));
    assert_eq!(error.public_code(), "AI_TOOL_AUTHORITY_UNAVAILABLE");
    let code = crate::classify_safe_application_tool_error(&error).expect("model-visible");
    assert_eq!(code, AiApplicationToolFailureCode::TemporarilyUnavailable);
    assert!(code.retryable());
    let output = AiApplicationToolFailureEnvelope::new(code).to_json();
    assert_eq!(
        output,
        serde_json::json!({"version": 1, "ok": false,
            "code": "temporarily_unavailable", "retryable": true})
    );
    assert!(!output.to_string().contains("ephemeral-test-authority"));

    // Nothing ran and no mutation claim was consumed: once the authority
    // service answers again, the same request executes exactly once.
    issuer.outage.store(false, Ordering::SeqCst);
    bridge
        .execute(&principal.reference(), &descriptor, request)
        .await
        .expect("fresh authority after the outage");
    assert_eq!(issuer.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_outage_claimed_after_mutation_transport_stays_an_uncertain_failure() {
    let (principal, target, descriptor, mut query_request, issuer, _, clock) = fixture();
    let mut request = query_request.clone();
    let mutation = into_mutation(&target, &descriptor, &mut request);
    let transport = Arc::new(OutageTransport(AtomicUsize::new(0)));
    let adapter = Arc::new(
        AiRemoteAuthenticatedGraphqlAdapter::new(
            issuer,
            transport.clone(),
            clock.clone(),
            AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
                .expect("limits"),
        )
        .with_operation_policy(AiRemoteGraphqlOperationPolicy::RegisteredQueriesAndMutations),
    );
    let bridge = bridge(&principal, target, adapter, clock.now());
    // The transport was invoked, so its claim cannot prove the mutation had
    // no effect. The bridge keeps it as an ordinary uncertain failure.
    let error = bridge
        .execute(&principal.reference(), &mutation, request)
        .await
        .expect_err("transport failure");
    assert!(matches!(error, ToolExecutionError::Execution));
    assert!(matches!(
        AiRuntime::map_tool_execution_error(error),
        AiError::ToolExecutionFailed
    ));
    assert_eq!(transport.0.load(Ordering::SeqCst), 1);

    // A read has no effect to repeat, so its outage stays retryable.
    query_request.invocation.tool_call_id = crate::AiToolCallId::new();
    let error = bridge
        .execute(&principal.reference(), &descriptor, query_request)
        .await
        .expect_err("transport failure");
    assert!(matches!(error, ToolExecutionError::AuthorityUnavailable));
    assert_eq!(transport.0.load(Ordering::SeqCst), 2);
}
