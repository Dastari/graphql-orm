use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::OrmSchemaModule;
use graphql_orm::graphql::orm::*;
use uuid::Uuid;

use super::schema::{OWN_TABLES, query_schema};
use super::{activity_state, session_activity};
use crate::persistence::*;
use crate::{AiError, AiOrmBackend, AiSessionActivityState, AiSessionEdge};

async fn database() -> Database<AiOrmBackend> {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let plan = db
        .schema()
        .plan_migration_to_entities(
            "activity-tests",
            "Activity metadata tests",
            crate::AiSchemaModule.entities(),
        )
        .await
        .unwrap();
    db.schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .unwrap();
    crate::orm_runtime_recovery::open_test_epoch(&db).await;
    db
}

async fn seed(
    db: &Database<AiOrmBackend>,
    owner: &str,
    states: &[&str],
    extra_assistant: bool,
) -> AiSessionEdge {
    let owner = owner.to_owned();
    let states = states.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let session = db
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let id = Uuid::new_v4();
                let session = tx
                    .insert::<AiSessionRecord>(CreateAiSessionRecordInput {
                        execution_selection: None,
                        id,
                        owner_principal_kind: "user".to_owned(),
                        owner_subject: owner,
                        tenant_id: Some("tenant".to_owned()),
                        scope_kind: "workspace".to_owned(),
                        scope_id: "scope".to_owned(),
                        title: "Metadata only".to_owned(),
                        title_revision: 0,
                        title_source: "user".to_owned(),
                        state: "active".to_owned(),
                        stream_head: 0,
                        message_head: states.len() as i64 + i64::from(extra_assistant),
                        last_activity_at: 100,
                        archived_at: None,
                        deleted_at: None,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                for (i, state) in states.into_iter().enumerate() {
                    let message_id = Uuid::new_v4();
                    let run_id = Uuid::new_v4();
                    tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
                        id: message_id,
                        session_id: id,
                        sequence: i as i64 + 1,
                        message_role: "user".to_owned(),
                        author_principal_kind: None,
                        author_subject: None,
                        client_message_id: None,
                        content_hash: None,
                        run_id: Some(run_id),
                        provider_kind: None,
                        provider_model: None,
                        protected_preview: None,
                        block_count: 0,
                        completion_state: "complete".to_owned(),
                        finalized_at: None,
                        content_purged_at: Some(100),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: Uuid::new_v4(),
                        session_id: id,
                        sequence: i as i64 + 1,
                        event_type: "message_queued".to_owned(),
                        run_id: Some(run_id),
                        causation_id: None,
                        correlation_id: "fixture".to_owned(),
                        protected_payload: serde_json::json!({"unreadable": true}),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.insert::<AiRunRecord>(CreateAiRunRecordInput {
                        effect_free_generation: None,
                        assistant_output_generation: None,
                        recovery_epoch_id: None,
                        execution_selection: None,
                        id: run_id,
                        session_id: id,
                        input_message_id: message_id,
                        principal_reference: serde_json::json!({}),
                        state,
                        attempt_id: None,
                        lease_owner: None,
                        lease_generation: 0,
                        lease_expires_at: None,
                        lease_heartbeat_at: None,
                        retry_count: 0,
                        next_attempt_at: None,
                        error_code: None,
                        latest_checkpoint_id: None,
                        cancellation_request_id: None,
                        cancellation_requested_at: None,
                        recovery_examined_at: 0,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                }
                if extra_assistant {
                    tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
                        id: Uuid::new_v4(),
                        session_id: id,
                        sequence: session.message_head,
                        message_role: "assistant".to_owned(),
                        author_principal_kind: None,
                        author_subject: None,
                        client_message_id: None,
                        content_hash: None,
                        run_id: None,
                        provider_kind: None,
                        provider_model: None,
                        protected_preview: None,
                        block_count: 0,
                        completion_state: "complete".to_owned(),
                        finalized_at: None,
                        content_purged_at: Some(100),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                }
                Ok(session)
            })
        })
        .await
        .unwrap();
    AiSessionEdge {
        node: crate::orm_sessions::session_view(&session).unwrap(),
        cursor: "unused".to_owned(),
    }
}

#[test]
fn activity_query_schema_admits_only_this_crates_reserved_tables() {
    let schema = query_schema().unwrap();
    let mut tables = schema.owned_table_names();
    tables.sort();
    let mut own = OWN_TABLES.map(str::to_owned).to_vec();
    own.sort();
    assert_eq!(tables, own);
    // Without the exact allowance the same definition is refused.
    let refused = schema.into_schema().validate().unwrap_err();
    assert!(
        refused
            .diagnostics()
            .iter()
            .any(|d| d.code == RuntimeSchemaDiagnosticCode::InvalidPhysicalName)
    );
}

#[test]
fn activity_query_schema_and_all_run_states_are_closed() {
    let schema = query_schema().unwrap();
    assert!(schema.schema().repository_only);
    let diagnostics = RuntimeSchema::from_static_entities(&[AiRunRecord::metadata()])
        .expect_err("restricted run metadata must not enter a served schema");
    assert!(
        diagnostics
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code
                == RuntimeSchemaDiagnosticCode::UnsupportedCapability
                && diagnostic.subject.as_deref() == Some("principal_reference"))
    );
    for state in [
        "queued",
        "leased",
        "running",
        "waiting_tool",
        "waiting_provider",
        "waiting_subscription",
        "retry_scheduled",
    ] {
        assert_eq!(activity_state(state), Some(AiSessionActivityState::Working));
    }
    for state in ["waiting_approval", "waiting_reauth"] {
        assert_eq!(activity_state(state), Some(AiSessionActivityState::Prompt));
    }
    for state in ["failed", "cancelled", "recovery_required"] {
        assert_eq!(activity_state(state), Some(AiSessionActivityState::Error));
    }
    assert_eq!(
        activity_state("completed"),
        Some(AiSessionActivityState::Done)
    );
    assert_eq!(activity_state("invented"), None);
}

#[tokio::test]
async fn newest_input_wins_with_no_inbox_or_content_and_late_old_completion() {
    let db = database().await;
    let edge = seed(&db, "owner", &["completed", "queued"], true).await;
    let result = session_activity(&db, "user", "owner", &[edge])
        .await
        .unwrap();
    assert_eq!(result[0].state, Some(AiSessionActivityState::Working));
    assert_eq!(result[0].input_message_sequence, Some(2));
    let run_id = result[0].run_id.unwrap();
    // Complete a DIFFERENT older run after the newer input exists. Arrival
    // order and timestamps must never replace the durable input ordering.
    db.transaction(TransactionMode::StateMachine, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query::<AiRunRecord>()
                .limit(2)
                .fetch_all()
                .await
                .map_err(OrmPublicError::from)?;
            let older = rows.iter().find(|row| row.id != run_id).unwrap();
            tx.compare_and_swap::<AiRunRecord>(
                &older.id,
                older.row_version,
                AiRunRecordWhereInput::default(),
                UpdateAiRunRecordInput {
                    state: Some("failed".to_owned()),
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
    let session = db
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiSessionRecord>()
                    .limit(1)
                    .fetch_one()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .unwrap()
        .unwrap();
    let edge = AiSessionEdge {
        node: crate::orm_sessions::session_view(&session).unwrap(),
        cursor: "unused".to_owned(),
    };
    let after = session_activity(&db, "user", "owner", &[edge])
        .await
        .unwrap();
    assert_eq!(after[0].run_id, Some(run_id));
    assert_eq!(after[0].state, Some(AiSessionActivityState::Working));
}

#[tokio::test]
async fn page_of_200_reads_only_newest_input_and_preserves_page_order() {
    let db = database().await;
    let states = [
        "failed",
        "completed",
        "cancelled",
        "waiting_approval",
        "waiting_reauth",
        "running",
    ];
    let mut edges = Vec::new();
    for i in 0..200 {
        edges.push(
            seed(
                &db,
                "owner",
                &["completed", "failed", states[i % states.len()]],
                true,
            )
            .await,
        );
    }
    let result = session_activity(&db, "user", "owner", &edges)
        .await
        .unwrap();
    assert_eq!(result.len(), 200);
    for (i, activity) in result.iter().enumerate() {
        assert_eq!(activity.session_id, edges[i].node.id);
        assert_eq!(activity.input_message_sequence, Some(3));
        assert_eq!(activity.state, activity_state(states[i % states.len()]));
    }
    assert!(matches!(
        session_activity(&db, "user", "stranger", &edges).await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        session_activity(&db, "api_token:service", "owner", &edges).await,
        Err(AiError::Conflict)
    ));
}

#[tokio::test]
async fn empty_is_prompt_but_missing_run_evidence_remains_unknown() {
    let db = database().await;
    let empty = seed(&db, "owner", &[], false).await;
    let mut missing = seed(&db, "owner", &["completed"], false).await;
    let id = missing.node.id;
    db.transaction(TransactionMode::StateMachine, move |tx| {
        Box::pin(async move {
            let rows = tx
                .query::<AiRunRecord>()
                .filter(AiRunRecordWhereInput {
                    session_id: Some(graphql_orm::graphql::filters::UuidFilter {
                        eq: Some(id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .limit(1)
                .fetch_all()
                .await
                .map_err(OrmPublicError::from)?;
            tx.delete_by_id::<AiRunRecord>(&rows[0].id)
                .await
                .map_err(OrmPublicError::from)?;
            Ok(())
        })
    })
    .await
    .unwrap();
    missing.cursor = "missing".to_owned();
    let result = session_activity(&db, "user", "owner", &[empty, missing])
        .await
        .unwrap();
    assert_eq!(result[0].state, Some(AiSessionActivityState::Prompt));
    assert_eq!(result[1].state, None);
}
