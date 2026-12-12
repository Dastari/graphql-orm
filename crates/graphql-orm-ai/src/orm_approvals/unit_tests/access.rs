use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use time::Duration;

use crate::persistence::{AiApprovalRecord, UpdateAiApprovalRecordInput};
use crate::{
    AiApprovalAccessEvidence, AiApprovalAccessPolicy, AiApprovalAction, AiApprovalDecision,
    AiApprovalId, AiApprovalService as _, AiError, AiScope, AiSessionId, DecideAiApprovalInput,
    RevokeAiApprovalInput,
};

use super::support::{approval_binding, fixture, request_wait, seed_running_tool};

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
