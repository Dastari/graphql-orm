//! Raised session-retention limits above 1,100 rows (#1577).
//!
//! Confirms constant-size keyset paging inside the retention transaction for
//! tool calls, messages, runs, and checkpoints—including exact overflow
//! lookahead and row-policy filtering—on SQLite and PostgreSQL.

use graphql_orm::graphql::orm::PaginationConfig;

use super::*;
use crate::AiSessionRetentionReport;

const OVER_NOT_IN_LIMIT: usize = 1_150;

async fn prune_with_limits(
    fixture: &PurgeFixture,
    database: &Database<AiOrmBackend>,
    limits: AiSessionRetentionLimits,
    after: Duration,
    passes: usize,
) -> AiSessionRetentionReport {
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(fixture.clock.now() + after)),
        limits,
    );
    let mut total = AiSessionRetentionReport::default();
    for _ in 0..passes {
        let mut cursor = None;
        loop {
            let page = service.prune_session_content(cursor).await.unwrap();
            total.sessions_scanned += page.sessions_scanned;
            total.sessions_failed += page.sessions_failed;
            total.sessions_changed += page.sessions_changed;
            total.deleting_session_tool_payloads_purged +=
                page.deleting_session_tool_payloads_purged;
            total.expired_tool_payloads_purged += page.expired_tool_payloads_purged;
            total.message_contents_purged += page.message_contents_purged;
            total.deleting_session_run_checkpoints_deleted +=
                page.deleting_session_run_checkpoints_deleted;
            total.deleting_sessions_finalized += page.deleting_sessions_finalized;
            total.tool_payload_purges_blocked += page.tool_payload_purges_blocked;
            total.raw_payload_purges_blocked += page.raw_payload_purges_blocked;
            total.run_checkpoint_purges_blocked += page.run_checkpoint_purges_blocked;
            cursor = page.next_session_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    total
}

async fn seed_closed_run(fixture: &PurgeFixture, session_id: Uuid, input_message_id: Uuid) -> Uuid {
    let run_id = Uuid::new_v4();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id,
            session_id,
            input_message_id,
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
            state: "completed".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 1,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
            effect_free_generation: None,
            assistant_output_generation: None,
        },
    )
    .await
    .unwrap();
    run_id
}

async fn seed_completed_tool_calls_and_steps(
    fixture: &PurgeFixture,
    run_id: Uuid,
    count: usize,
    completed_at: i64,
) -> Vec<Uuid> {
    let mut call_ids = Vec::with_capacity(count);
    let mut call_rows = Vec::with_capacity(count);
    let mut step_rows = Vec::with_capacity(count);
    let fingerprint = fixture.tool_fingerprint.replace('\'', "''");
    let arg_hash = "a".repeat(64);
    for index in 0..count {
        let call_id = Uuid::new_v4();
        call_ids.push(call_id);
        let started_at = completed_at - 1;
        call_rows.push(format!(
            "('{call_id}', '{run_id}', 'key-{call_id}', 'call-{call_id}', \
             'local_harness', 'purge-test', NULL, NULL, \
             0, {index}, 'application.read', '{fingerprint}', NULL, NULL, NULL, \
             '{{\"c\":\"args\"}}', '{arg_hash}', '{{\"c\":\"result\"}}', NULL, NULL, 'read_only', \
             NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, \
             1, 'completed', {started_at}, {completed_at}, 0)"
        ));
        step_rows.push(format!(
            "('{call_id}', '{run_id}', {index}, 'application_tool', 'completed', 1, \
             {started_at}, {completed_at}, NULL, 0)"
        ));
    }
    for chunk in call_rows.chunks(200) {
        let sql = format!(
            "INSERT INTO graphql_orm_ai_tool_calls \
             (id, run_id, provider_call_key, provider_call_id, provider_kind, provider_model, \
              provider_response_id, budget_reservation_id, provider_turn_index, tool_call_index, \
              tool_id, tool_fingerprint, provider_tool_id, provider_tool_fingerprint, \
              execution_provenance, protected_arguments, argument_hash, protected_result, \
              protected_result_source, payload_purged_at, risk, authorization_code, \
              authorization_policy_version, authorization_state_digest, \
              disclosure_schema_fingerprint, result_classification, result_egress_decision_id, \
              result_egress_manifest_hash, application_audit_ref, approval_id, idempotency_key, \
              correlation_id, causation_id, delegation_reference, lease_generation, state, \
              created_at, completed_at, row_version) VALUES {}",
            chunk.join(", ")
        );
        crate::seeded_rows::execute(&fixture.database, &sql).await;
    }
    for chunk in step_rows.chunks(200) {
        let sql = format!(
            "INSERT INTO graphql_orm_ai_run_steps \
             (id, run_id, step_index, step_kind, state, lease_generation, started_at, \
              finished_at, error_code, row_version) VALUES {}",
            chunk.join(", ")
        );
        crate::seeded_rows::execute(&fixture.database, &sql).await;
    }
    call_ids
}

async fn seed_finalized_messages(
    fixture: &PurgeFixture,
    session_id: Uuid,
    run_id: Uuid,
    count: usize,
    finalized_at: i64,
) {
    let mut message_rows = Vec::with_capacity(count);
    let mut block_rows = Vec::with_capacity(count);
    for index in 0..count {
        let message_id = Uuid::new_v4();
        let block_id = Uuid::new_v4();
        let sequence = index + 1;
        message_rows.push(format!(
            "('{message_id}', '{session_id}', {sequence}, 'assistant', NULL, NULL, NULL, NULL, \
             '{run_id}', NULL, NULL, '{{\"c\":\"preview\"}}', 1, 'complete', {finalized_at}, \
             {finalized_at}, NULL, 0)"
        ));
        block_rows.push(format!(
            "('{block_id}', '{message_id}', 0, 'text', '{{\"c\":\"block\"}}', 5, 1, {finalized_at})"
        ));
    }
    for chunk in message_rows.chunks(200) {
        let sql = format!(
            "INSERT INTO graphql_orm_ai_messages \
             (id, session_id, sequence, message_role, author_principal_kind, author_subject, \
              client_message_id, content_hash, run_id, provider_kind, provider_model, \
              protected_preview, block_count, completion_state, created_at, finalized_at, \
              content_purged_at, row_version) VALUES {}",
            chunk.join(", ")
        );
        crate::seeded_rows::execute(&fixture.database, &sql).await;
    }
    for chunk in block_rows.chunks(200) {
        let sql = format!(
            "INSERT INTO graphql_orm_ai_message_blocks \
             (id, message_id, block_index, block_kind, protected_content, byte_count, \
              line_count, created_at) VALUES {}",
            chunk.join(", ")
        );
        crate::seeded_rows::execute(&fixture.database, &sql).await;
    }
    AiSessionRecord::update_by_id(
        &fixture.database,
        &session_id,
        UpdateAiSessionRecordInput {
            message_head: Some(i64::try_from(count).unwrap()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

/// #1577: A deleting session with more than 1,100 tool calls and more than
/// 1,100 messages purges and finalizes cleanly when limits are raised above
/// 1,100, and blocks cleanly (without failing) when the limit is below the row
/// count.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_raised_limits_purge_over_1100_tool_calls_and_messages() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    let session_id = fixture.open_session().await;
    let run_id = seed_closed_run(&fixture, session_id, Uuid::new_v4()).await;
    let completed_at = fixture.clock.now().unix_timestamp();
    let call_ids =
        seed_completed_tool_calls_and_steps(&fixture, run_id, OVER_NOT_IN_LIMIT, completed_at)
            .await;
    seed_finalized_messages(
        &fixture,
        session_id,
        run_id,
        OVER_NOT_IN_LIMIT,
        completed_at,
    )
    .await;
    fixture.delete_session(session_id).await;

    let paged_db = fixture
        .database
        .clone()
        .with_pagination_config(PaginationConfig::explicit_only(100));

    // 1. Overflow check above 1,100: limit = 1,149 for 1,150 tool calls must
    //    block cleanly with `sessions_failed == 0`, without failing at 1,000.
    let tight_limits = AiSessionRetentionLimits::new(10, 500, 2_000, 5_000)
        .unwrap()
        .with_tool_payload_limits(OVER_NOT_IN_LIMIT - 1, 2_000)
        .unwrap();
    let blocked =
        prune_with_limits(&fixture, &paged_db, tight_limits, Duration::minutes(5), 1).await;
    assert_eq!(blocked.sessions_failed, 0, "{blocked:?}");
    assert_eq!(blocked.tool_payload_purges_blocked, 1, "{blocked:?}");
    assert_eq!(
        blocked.deleting_session_tool_payloads_purged, 0,
        "{blocked:?}"
    );
    assert_eq!(fixture.session_state(session_id).await, "deleting");

    // 2. Raised limits above 1,150: tool calls, steps, and all 1,150 messages
    //    (validated in sequence order during finalization) purge and finalize.
    let raised_limits = AiSessionRetentionLimits::new(10, 500, 2_000, 5_000)
        .unwrap()
        .with_tool_payload_limits(2_000, 2_000)
        .unwrap();
    let purged =
        prune_with_limits(&fixture, &paged_db, raised_limits, Duration::minutes(5), 5).await;
    assert_eq!(purged.sessions_failed, 0, "{purged:?}");
    assert_eq!(purged.tool_payload_purges_blocked, 0, "{purged:?}");
    assert_eq!(
        purged.deleting_session_tool_payloads_purged,
        u32::try_from(OVER_NOT_IN_LIMIT).unwrap(),
        "{purged:?}"
    );
    assert_eq!(
        purged.message_contents_purged,
        u32::try_from(OVER_NOT_IN_LIMIT).unwrap(),
        "{purged:?}"
    );
    assert_eq!(purged.deleting_sessions_finalized, 1, "{purged:?}");
    assert_eq!(fixture.session_state(session_id).await, "deleted");
    assert!(
        fixture
            .tool_call((*call_ids.first().unwrap()).into())
            .await
            .payload_purged_at
            .is_some()
    );
    assert!(
        fixture
            .tool_call((*call_ids.last().unwrap()).into())
            .await
            .payload_purged_at
            .is_some()
    );
}

/// #1577: A deleting session with more than 1,100 closed runs also exercises
/// every chunked `run_id IN (...)` query across tool collection, checkpoint
/// verification, and finalization without hitting `MAX_FILTER_LIST_OPERANDS`.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_raised_limits_handle_over_1100_runs_and_overflow() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    let session_id = fixture.open_session().await;
    let now_ts = fixture.clock.now().unix_timestamp();
    let principal_json = serde_json::to_string(&fixture.principal.reference())
        .unwrap()
        .replace('\'', "''");
    let mut run_rows = Vec::with_capacity(OVER_NOT_IN_LIMIT);
    let mut first_run_id = Uuid::nil();
    for index in 0..OVER_NOT_IN_LIMIT {
        let run_id = Uuid::new_v4();
        if index == 0 {
            first_run_id = run_id;
        }
        let msg_id = Uuid::new_v4();
        run_rows.push(format!(
            "('{run_id}', '{session_id}', '{msg_id}', '{principal_json}', NULL, 'completed', \
             NULL, NULL, 1, NULL, NULL, 0, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, {now_ts}, 0)"
        ));
    }
    for chunk in run_rows.chunks(200) {
        let sql = format!(
            "INSERT INTO graphql_orm_ai_runs \
             (id, session_id, input_message_id, principal_reference, execution_selection, state, \
              attempt_id, lease_owner, lease_generation, lease_expires_at, lease_heartbeat_at, \
              retry_count, next_attempt_at, error_code, latest_checkpoint_id, recovery_epoch_id, \
              cancellation_request_id, cancellation_requested_at, recovery_examined_at, \
              effect_free_generation, created_at, row_version) VALUES {}",
            chunk.join(", ")
        );
        crate::seeded_rows::execute(&fixture.database, &sql).await;
    }
    // Seed 1 tool call on the first run so every run_id IN (...) phase executes.
    let call_ids = seed_completed_tool_calls_and_steps(&fixture, first_run_id, 1, now_ts).await;
    fixture.delete_session(session_id).await;

    let paged_db = fixture
        .database
        .clone()
        .with_pagination_config(PaginationConfig::explicit_only(100));

    // Limit below 1,150 must block cleanly without failing.
    let tight_limits = AiSessionRetentionLimits::new(10, 500, 100, 500)
        .unwrap()
        .with_run_checkpoint_limits(OVER_NOT_IN_LIMIT - 1, 500)
        .unwrap();
    let blocked =
        prune_with_limits(&fixture, &paged_db, tight_limits, Duration::minutes(5), 1).await;
    assert_eq!(blocked.sessions_failed, 0, "{blocked:?}");
    assert_eq!(blocked.tool_payload_purges_blocked, 1, "{blocked:?}");
    assert_eq!(fixture.session_state(session_id).await, "deleting");

    // Raised run limit above 1,150 loads all runs, purges the call, and finalizes.
    let raised_limits = AiSessionRetentionLimits::new(10, 500, 100, 500)
        .unwrap()
        .with_run_checkpoint_limits(2_000, 2_000)
        .unwrap()
        .with_tool_payload_limits(2_000, 2_000)
        .unwrap();
    let finalized =
        prune_with_limits(&fixture, &paged_db, raised_limits, Duration::minutes(5), 5).await;
    assert_eq!(finalized.sessions_failed, 0, "{finalized:?}");
    assert_eq!(
        finalized.deleting_session_tool_payloads_purged, 1,
        "{finalized:?}"
    );
    assert_eq!(finalized.deleting_sessions_finalized, 1, "{finalized:?}");
    assert_eq!(fixture.session_state(session_id).await, "deleted");
    assert!(
        fixture
            .tool_call(call_ids[0].into())
            .await
            .payload_purged_at
            .is_some()
    );
}

/// #1577: Keyset paging preserves row-policy filtering across more than 1,100
/// rows without duplicate or skipped visible rows or scan-budget failures.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_paging_preserves_row_policy_filtering_above_1100_rows() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    let session_id = fixture.open_session().await;
    let run_id = seed_closed_run(&fixture, session_id, Uuid::new_v4()).await;
    let completed_at = fixture.clock.now().unix_timestamp();
    let mut call_ids =
        seed_completed_tool_calls_and_steps(&fixture, run_id, OVER_NOT_IN_LIMIT, completed_at)
            .await;
    call_ids.sort();
    let hidden_call = call_ids[OVER_NOT_IN_LIMIT / 2];

    let hidden = HiddenRows::default();
    hidden.hide("AiToolCallRecord", hidden_call);
    let guarded = hidden
        .guard(&fixture.database)
        .with_pagination_config(PaginationConfig::explicit_only(100));

    let raised_limits = AiSessionRetentionLimits::new(10, 500, 2_000, 5_000)
        .unwrap()
        .with_tool_payload_limits(2_000, 2_000)
        .unwrap();
    let report = prune_with_limits(&fixture, &guarded, raised_limits, Duration::days(2), 1).await;
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    assert_eq!(
        report.expired_tool_payloads_purged,
        u32::try_from(OVER_NOT_IN_LIMIT - 1).unwrap(),
        "every visible expired tool call above 1,100 must purge: {report:?}"
    );
    assert!(
        fixture
            .tool_call(hidden_call.into())
            .await
            .payload_purged_at
            .is_none(),
        "hidden tool call must stay untouched"
    );
    assert!(
        fixture
            .tool_call(call_ids[0].into())
            .await
            .payload_purged_at
            .is_some()
    );
    assert!(
        fixture
            .tool_call((*call_ids.last().unwrap()).into())
            .await
            .payload_purged_at
            .is_some()
    );
}
