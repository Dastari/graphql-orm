//! Session retention on SQL Server.

use std::sync::Arc;

use time::Duration;

use super::PurgeFixture;
use crate::persistence::{AiRunStepRecord, AiToolCallRecord};
use crate::{
    AiError, AiSessionRetentionLimits, AiSessionRetentionService as _, OrmAiSessionRetentionService,
};

/// Retention refuses to run on SQL Server, which cannot purge the append-only
/// checkpoints. What a closed run left open in an active session stays as it
/// is, so the missing proof that no row is hidden has no effect there.
#[tokio::test]
#[ignore = "uses test-owned disposable SQL Server container"]
async fn database_parity_retention_leaves_active_sessions_alone_on_sql_server() {
    let fixture = PurgeFixture::new().await;
    let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "UPDATE graphql_orm_ai_runs SET state = 'completed', lease_owner = NULL, \
             lease_expires_at = NULL, lease_heartbeat_at = NULL WHERE id = '{}'",
            lease.run_id().0
        ),
    )
    .await;
    let retention = OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        Arc::new(agql_auth::FixedClock::new(
            agql_auth::Clock::now(fixture.clock.as_ref()) + Duration::days(2),
        )),
        AiSessionRetentionLimits::default(),
    );
    assert!(matches!(
        retention.prune_session_content(None).await,
        Err(AiError::InvalidConfiguration(_))
    ));
    let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.state, "executing");
    assert!(call.completed_at.is_none());
    assert!(call.protected_arguments.is_some());
    let step = AiRunStepRecord::find_by_id(&fixture.database, &call_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(step.state, "running");
}
