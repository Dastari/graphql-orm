use std::collections::HashMap;
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use time::Duration;

use super::tests_support::{
    approval_binding, fixture, fixture_on, other_tenant_principal, request_wait, seed_running_tool,
};
use super::types::HIGH_IMPACT_RISK;
use crate::persistence::{
    AiApprovalRecord, AiRunRecord, AiToolCallRecord, UpdateAiApprovalRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{
    AiApprovalAccessEvidence, AiApprovalAccessPolicy, AiApprovalAction, AiApprovalDecision,
    AiApprovalId, AiApprovalService, AiError, AiScope, AiSessionId, DecideAiApprovalInput,
    RevokeAiApprovalInput,
};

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
