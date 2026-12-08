use std::sync::Arc;
use std::sync::atomic::Ordering;

use agql_auth::{Clock, ResolvedPrincipal};
use serde_json::json;
use time::{Duration, OffsetDateTime};

use super::tests_support::{IssuerCrossingFreshnessBoundary, fixture, static_binding};
use super::{AiRemoteAuthenticatedGraphqlAdapter, AiRemoteGraphqlExecutionLimits};
use crate::{
    AuthenticatedGraphqlExecutor, GraphqlOperationContract, GraphqlRequestContextFactory,
    ToolExecutionError,
};

#[tokio::test]
async fn retained_registration_cannot_authorize_a_different_consistent_contract() {
    let (principal, target, descriptor, request, issuer, transport, clock) = fixture();
    let resolved =
        ResolvedPrincipal::new(principal.reference(), principal, clock.now()).expect("principal");
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer.clone(),
        transport.clone(),
        clock,
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits"),
    );
    let binding = static_binding(&descriptor, &request);
    let mut changed = request.clone();
    changed.document = "query ReadOtherRecord { otherRecord { recordId } }".to_owned();
    changed.operation_name = "ReadOtherRecord".to_owned();
    changed.contract = GraphqlOperationContract::new(
        target.id.clone(),
        target.schema_fingerprint.clone(),
        &changed.operation_name,
        &changed.document,
        "projection-v1",
        "disclosure-v1",
    )
    .expect("internally consistent alternate contract");
    assert!(matches!(
        adapter
            .build_registered(&resolved, &target, &binding, &changed)
            .await,
        Err(ToolExecutionError::StaleContract)
    ));
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 0);
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn query_context_cannot_transport_replaced_document_or_operation_name() {
    let (principal, target, descriptor, request, issuer, transport, clock) = fixture();
    let resolved =
        ResolvedPrincipal::new(principal.reference(), principal, clock.now()).expect("principal");
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer,
        transport.clone(),
        clock,
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits"),
    );
    for replace_document in [false, true] {
        let context = adapter
            .build_registered(
                &resolved,
                &target,
                &static_binding(&descriptor, &request),
                &request,
            )
            .await
            .expect("query context");
        let mut changed = request.clone();
        if replace_document {
            changed.document = "mutation ReadRecord { deleteAllRecords }".to_owned();
        } else {
            changed.operation_name = "OtherOperation".to_owned();
        }
        assert!(adapter.execute(context, changed).await.is_err());
    }
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn swapped_request_is_rejected_before_private_transport() {
    let (principal, target, descriptor, request, issuer, transport, clock) = fixture();
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer,
        transport.clone(),
        clock,
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits should validate"),
    );
    let resolved = ResolvedPrincipal::new(
        principal.reference(),
        principal,
        OffsetDateTime::from_unix_timestamp(2_000_000_000).expect("test time should validate"),
    )
    .expect("principal should resolve");
    let context = adapter
        .build_registered(
            &resolved,
            &target,
            &static_binding(&descriptor, &request),
            &request,
        )
        .await
        .expect("context should build");
    let mut swapped = request;
    swapped.variables = json!({"recordId": "55"});
    assert!(matches!(
        adapter.execute(context, swapped).await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn expired_authority_is_rejected_before_private_transport() {
    let (principal, target, descriptor, request, issuer, transport, clock) = fixture();
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer,
        transport.clone(),
        clock.clone(),
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
            .expect("limits should validate"),
    );
    let resolved = ResolvedPrincipal::new(principal.reference(), principal, clock.now())
        .expect("principal should resolve");
    let context = adapter
        .build_registered(
            &resolved,
            &target,
            &static_binding(&descriptor, &request),
            &request,
        )
        .await
        .expect("context should build");

    clock.advance_seconds(30);

    assert!(matches!(
        adapter.execute(context, request).await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn context_from_another_adapter_is_rejected() {
    let (principal, target, descriptor, request, issuer, transport, clock) = fixture();
    let limits = AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(30))
        .expect("limits should validate");
    let first = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer.clone(),
        transport.clone(),
        clock.clone(),
        limits,
    );
    let second =
        AiRemoteAuthenticatedGraphqlAdapter::new(issuer, transport.clone(), clock.clone(), limits);
    let resolved = ResolvedPrincipal::new(principal.reference(), principal, clock.now())
        .expect("principal should resolve");
    let context = first
        .build_registered(
            &resolved,
            &target,
            &static_binding(&descriptor, &request),
            &request,
        )
        .await
        .expect("context should build");

    assert!(matches!(
        second.execute(context, request).await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stale_principal_and_recursive_document_fail_before_issuance() {
    let (principal, target, descriptor, mut request, issuer, transport, clock) = fixture();
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        issuer.clone(),
        transport,
        clock.clone(),
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(10))
            .expect("limits should validate"),
    );
    let stale = ResolvedPrincipal::new(
        principal.reference(),
        principal.clone(),
        clock.now() - Duration::seconds(11),
    )
    .expect("principal should resolve");
    assert!(matches!(
        adapter
            .build_registered(
                &stale,
                &target,
                &static_binding(&descriptor, &request),
                &request,
            )
            .await,
        Err(ToolExecutionError::Reauthorization)
    ));

    let binding = static_binding(&descriptor, &request);
    let current = ResolvedPrincipal::new(principal.reference(), principal, clock.now())
        .expect("principal should resolve");
    for recursive_document in [
        "query InspectAi { __schema { queryType { name } } }",
        "query InspectAi { ai { aiSessions { id } } }",
        "query InspectAi { _service { sdl } }",
        "query InspectAi { _entities(representations: []) { __typename } }",
    ] {
        request.document = recursive_document.to_owned();
        request.contract = GraphqlOperationContract::new(
            target.id.clone(),
            target.schema_fingerprint.clone(),
            "InspectAi",
            recursive_document,
            "projection-v1",
            "disclosure-v1",
        )
        .expect("contract should validate");
        request.operation_name = "InspectAi".to_owned();
        assert!(
            matches!(
                adapter
                    .build_registered(&current, &target, &binding, &request)
                    .await,
                Err(ToolExecutionError::InvalidTarget)
            ),
            "{recursive_document}"
        );
    }
    assert_eq!(issuer.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn issuance_cannot_cross_the_principal_freshness_boundary() {
    let (principal, target, descriptor, request, _issuer, transport, clock) = fixture();
    let adapter = AiRemoteAuthenticatedGraphqlAdapter::new(
        Arc::new(IssuerCrossingFreshnessBoundary {
            clock: clock.clone(),
        }),
        transport.clone(),
        clock.clone(),
        AiRemoteGraphqlExecutionLimits::new(Duration::seconds(30), Duration::seconds(10))
            .expect("limits should validate"),
    );
    let resolved = ResolvedPrincipal::new(principal.reference(), principal, clock.now())
        .expect("principal should resolve");

    assert!(matches!(
        adapter
            .build_registered(
                &resolved,
                &target,
                &static_binding(&descriptor, &request),
                &request,
            )
            .await,
        Err(ToolExecutionError::Authorization)
    ));
    assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
}
