use std::collections::HashMap;
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use time::Duration;

use crate::orm_approvals::context::HIGH_IMPACT_RISK;
use crate::persistence::{
    AiApprovalRecord, AiInboxEventRecord, AiInboxEventRecordWhereInput, AiRunRecord,
    AiToolCallRecord, UpdateAiToolCallRecordInput,
};
use crate::{AiApprovalService as _, AiError, AiScope, AiSessionId};

use super::support::{approval_binding, fixture, seed_running_tool};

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
async fn triage_pending_turn_end_unsettles_when_real_approval_is_requested_and_refuses_settle() {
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
