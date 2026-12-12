use std::sync::Arc;

use agql_auth::{AuthPrincipal, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use time::Duration;
use uuid::Uuid;

use crate::persistence::{
    AiApprovalRecord, AiRunRecord, AiSessionEventRecord, AiSessionEventRecordWhereInput,
    AiToolCallRecord, UpdateAiApprovalRecordInput, UpdateAiRunRecordInput,
};
use crate::{
    AiApprovalBinding, AiApprovalDecision, AiApprovalId, AiApprovalService as _,
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiError, AiRunId, AiScope,
    DecideAiApprovalInput, RevokeAiApprovalInput,
};

use super::support::{
    Fixture, approved_wait, fixture, fixture_on, fixture_with_wait_policy, other_tenant_principal,
    request_wait,
};

/// A session-bound delegation narrowed to one exact operation for `principal`.
fn delegated_request_principal(principal: &AuthPrincipal) -> AuthPrincipal {
    let AuthPrincipal::User(mut user) = principal.clone() else {
        unreachable!("approval fixture principal is a user session")
    };
    user.token_claims.grant_kind = Some(agql_auth::AccessTokenGrantKind::SessionBoundDelegation);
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
    async fn resolve(&self, _: &PrincipalReference) -> agql_auth::AuthResult<ResolvedPrincipal> {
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
