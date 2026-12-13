//! Approval waits of sessions that are being deleted.

use std::sync::Arc;

use agql_auth::{AuthPrincipal, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::prelude::Database;
use time::Duration;
use uuid::Uuid;

use crate::persistence::*;
use crate::{
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiError, AiOrmBackend,
    AiRequestedApproval, AiScope, AiSessionRetentionLimits, AiSessionRetentionService as _,
    AiSessionService as _, OrmAiSessionRetentionService, OrmAiSessionService,
};

use super::support::{Fixture, Protection, approval, approved_wait, fixture, request_wait, run};
use super::wait_closure::AllowSessions;

/// The host no longer resolves any principal: the account was disabled or
/// removed, or the identity service is down. The two look the same here.
pub(super) struct NoPrincipal;

#[async_trait]
impl CurrentPrincipalResolver for NoPrincipal {
    async fn resolve(&self, _: &PrincipalReference) -> agql_auth::AuthResult<ResolvedPrincipal> {
        Err(agql_auth::AuthError::Forbidden)
    }
}

struct NoProtection;

#[async_trait]
impl AiContentProtectionPolicyResolver for NoProtection {
    async fn resolve(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Err(AiError::Forbidden)
    }
}

pub(super) async fn delete_session(fixture: &Fixture, requested: &AiRequestedApproval) {
    let sessions = OrmAiSessionService::new(
        fixture.database.clone(),
        Arc::new(AllowSessions),
        Arc::new(Protection(fixture.scope.clone())),
        Arc::new(crate::DatabaseManagedContentProtector),
    );
    assert!(
        sessions
            .delete_session(&fixture.principal, requested.lease().session_id())
            .await
            .expect("the owner should delete the session")
    );
}

/// Session event types of the run, and its wait-reconciliation audit codes.
async fn events_and_audits(fixture: &Fixture, run: &AiRunRecord) -> (Vec<String>, Vec<String>) {
    let (run_id, session_id) = (run.id, run.session_id);
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let events = tx
                    .query::<AiSessionEventRecord>()
                    .filter(AiSessionEventRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let audits = tx
                    .query::<AiAuditEventRecord>()
                    .filter(AiAuditEventRecordWhereInput {
                        action: Some(StringFilter {
                            eq: Some("ai.run.approval_wait_reconcile".to_owned()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(100)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((
                    events.into_iter().map(|event| event.event_type).collect(),
                    audits
                        .into_iter()
                        .filter(|audit| audit.resource_reference == run_id.to_string())
                        .map(|audit| audit.reason_code)
                        .collect(),
                ))
            })
        })
        .await
        .unwrap()
}

/// Runs the real retention service past the deleted-content cutoff until the
/// session is finalized, or gives up after a bounded number of passes.
pub(super) async fn purge(fixture: &Fixture, session_id: Uuid) -> bool {
    AiRetentionPolicyRecord::insert(
        &fixture.database,
        CreateAiRetentionPolicyRecordInput {
            scope_key: Some(crate::ai_scope_key(&fixture.scope)),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            message_retention_seconds: Some(60),
            delta_retention_seconds: 60,
            raw_payload_retention_seconds: 60,
            audit_retention_seconds: 60,
            deleted_content_purge_seconds: 60,
            provider_file_delete_required: true,
            inbox_event_retention_seconds: Some(60),
            inbox_minimum_events: Some(1),
        },
    )
    .await
    .expect("retention policy should seed");
    let latest = AiSessionRecord::find_by_id(&fixture.database, &session_id)
        .await
        .unwrap()
        .unwrap()
        .last_activity_at
        .max(fixture.now.unix_timestamp());
    let service = OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        Arc::new(agql_auth::FixedClock::new(
            time::OffsetDateTime::from_unix_timestamp(latest + 7 * 86_400).unwrap(),
        )),
        AiSessionRetentionLimits::new(10, 100, 100, 100).unwrap(),
    );
    for _ in 0..12 {
        let report = service.prune_session_content(None).await.unwrap();
        assert_eq!(report.sessions_failed, 0, "{report:?}");
        let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
            .await
            .unwrap()
            .unwrap();
        if session.state == "deleted" {
            return true;
        }
    }
    false
}

#[tokio::test]
async fn a_deleted_session_is_purged_when_its_waiting_runs_principal_cannot_be_resolved() {
    for (case, approved) in [
        ("resolves", false),
        ("resolver", false),
        ("resolver", true),
        ("protection", false),
    ] {
        let mut fixture = fixture().await;
        let requested = if approved {
            approved_wait(&fixture).await.1
        } else {
            request_wait(&fixture, fixture.now + Duration::hours(2))
                .await
                .0
        };
        delete_session(&fixture, &requested).await;
        match case {
            "resolver" => {
                fixture.reconciliation_service.principal_resolver =
                    (Arc::new(NoPrincipal) as Arc<dyn CurrentPrincipalResolver>).into();
            }
            "protection" => {
                fixture.reconciliation_service.protection_policy = Arc::new(NoProtection);
            }
            _ => {}
        }

        let report = fixture
            .reconciliation_service
            .reconcile_waits("deleted-session")
            .await
            .unwrap();
        assert_eq!(report.cancelled_expired, 1, "{case}: {report:?}");
        assert_eq!(report.skipped, 0, "{case}: {report:?}");

        let closed = run(&fixture, &requested).await;
        assert_eq!(closed.state, "cancelled", "{case}");
        assert_eq!(
            closed.error_code.as_deref(),
            Some("approval_wait_session_unavailable"),
            "{case}"
        );
        let approval = approval(&fixture, &requested).await;
        assert_eq!(approval.state, "expired", "{case}");
        assert_eq!(approval.consumed_uses, 0, "{case}");
        assert!(approval.consumed_at.is_none(), "{case}");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &approval.tool_call_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "approval_expired", "{case}");
        assert!(call.protected_result.is_none(), "{case}");
        let budget = AiBudgetReservationRecord::find_by_id(
            &fixture.database,
            &call.budget_reservation_id.unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(budget.state, "committed", "{case}");
        let (events, audits) = events_and_audits(&fixture, &closed).await;
        assert_eq!(
            events.iter().filter(|e| *e == "run_cancelled").count(),
            1,
            "{case}: {events:?}"
        );
        // The protected event needs the owner's protection policy; without
        // one only the content-free terminal event is written.
        assert_eq!(
            events.iter().any(|e| e == "approval_wait_reconciled"),
            case == "resolves",
            "{case}: {events:?}"
        );
        assert_eq!(audits, ["approval_wait_session_unavailable"], "{case}");
        assert!(
            fixture
                .run_service
                .claim_next_approved("after-closure")
                .await
                .unwrap()
                .is_none(),
            "{case}"
        );
        assert!(
            purge(&fixture, closed.session_id).await,
            "{case}: retention should finalize the deleted session"
        );
    }
}

#[tokio::test]
async fn a_resolver_failure_leaves_waits_of_sessions_that_are_not_being_deleted() {
    for archived in [false, true] {
        let mut fixture = fixture().await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        if archived {
            AiSessionRecord::update_by_id(
                &fixture.database,
                &requested.lease().session_id().0,
                UpdateAiSessionRecordInput {
                    state: Some("archived".to_owned()),
                    archived_at: Some(Some(fixture.now.unix_timestamp())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        fixture.reconciliation_service.principal_resolver =
            (Arc::new(NoPrincipal) as Arc<dyn CurrentPrincipalResolver>).into();
        let report = fixture
            .reconciliation_service
            .reconcile_waits("identity-outage")
            .await
            .unwrap();
        assert_eq!(report.skipped, 1, "archived={archived}: {report:?}");
        let after = run(&fixture, &requested).await;
        assert_eq!(after.state, "waiting_approval", "archived={archived}");
        assert!(after.error_code.is_none(), "archived={archived}");
        assert_eq!(approval(&fixture, &requested).await.state, "pending");
    }
}

/// The session is active again by the time the identity service fails.
struct RestoringResolver(Database<AiOrmBackend>, Uuid);

#[async_trait]
impl CurrentPrincipalResolver for RestoringResolver {
    async fn resolve(&self, _: &PrincipalReference) -> agql_auth::AuthResult<ResolvedPrincipal> {
        AiSessionRecord::update_by_id(
            &self.0,
            &self.1,
            UpdateAiSessionRecordInput {
                state: Some("active".to_owned()),
                deleted_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        Err(agql_auth::AuthError::Forbidden)
    }
}

/// Only a session that is still being deleted when the wait closes excuses
/// the missing principal.
#[tokio::test]
async fn a_wait_stays_open_when_its_session_is_no_longer_being_deleted() {
    let mut fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
    delete_session(&fixture, &requested).await;
    fixture.reconciliation_service.principal_resolver = (Arc::new(RestoringResolver(
        fixture.database.clone(),
        requested.lease().session_id().0,
    ))
        as Arc<dyn CurrentPrincipalResolver>)
        .into();
    let report = fixture
        .reconciliation_service
        .reconcile_waits("late-check")
        .await
        .unwrap();
    assert_eq!(report.cancelled_expired, 0, "{report:?}");
    let after = run(&fixture, &requested).await;
    assert_eq!(after.state, "waiting_approval");
    assert!(after.error_code.is_none());
    assert_eq!(approval(&fixture, &requested).await.state, "pending");
}
