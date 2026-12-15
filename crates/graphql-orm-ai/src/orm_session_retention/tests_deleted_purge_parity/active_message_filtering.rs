//! Active-session message retention under ORM row policies and PostgreSQL
//! row-level security (#1593).

use super::*;
use crate::AiSessionRetentionReport;
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, CreateAiProviderSessionBindingRecordInput,
};

const LATER: Duration = Duration::days(2);
const MESSAGE_RETENTION_SECONDS: i64 = 60;

async fn set_message_retention_seconds(fixture: &PurgeFixture, seconds: Option<i64>) {
    fixture.ensure_retention_policy().await;
    let scope_key = crate::ai_scope_key(&fixture.scope);
    let policy = AiRetentionPolicyRecord::query(fixture.database.pool())
        .filter(AiRetentionPolicyRecordWhereInput {
            scope_key: Some(StringFilter {
                eq: Some(scope_key),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(1)
        .fetch_one()
        .await
        .unwrap()
        .expect("retention policy should exist");
    AiRetentionPolicyRecord::update_by_id(
        &fixture.database,
        &policy.id,
        UpdateAiRetentionPolicyRecordInput {
            message_retention_seconds: Some(seconds),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn set_deleted_content_purge_seconds(fixture: &PurgeFixture, seconds: i64) {
    fixture.ensure_retention_policy().await;
    let scope_key = crate::ai_scope_key(&fixture.scope);
    let policy = AiRetentionPolicyRecord::query(fixture.database.pool())
        .filter(AiRetentionPolicyRecordWhereInput {
            scope_key: Some(StringFilter {
                eq: Some(scope_key),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(1)
        .fetch_one()
        .await
        .unwrap()
        .expect("retention policy should exist");
    AiRetentionPolicyRecord::update_by_id(
        &fixture.database,
        &policy.id,
        UpdateAiRetentionPolicyRecordInput {
            deleted_content_purge_seconds: Some(seconds),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn seed_closed_run(fixture: &PurgeFixture, session_id: Uuid, input_message_id: Uuid) -> Uuid {
    let run_id = Uuid::new_v4();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            recovery_epoch_id: None,
            execution_selection: None,
            effect_free_generation: None,
            assistant_output_generation: None,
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
        },
    )
    .await
    .unwrap();
    run_id
}

async fn seed_message_with_block(
    fixture: &PurgeFixture,
    session_id: Uuid,
    run_id: Uuid,
    sequence: i64,
    finalized_at: i64,
    already_purged_at: Option<i64>,
) -> (Uuid, Option<Uuid>) {
    let msg_id = Uuid::new_v4();
    let purged = already_purged_at.is_some();
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: msg_id,
            session_id,
            sequence,
            message_role: if sequence % 2 == 1 {
                "user".to_owned()
            } else {
                "assistant".to_owned()
            },
            author_principal_kind: (sequence % 2 == 1).then(|| "user".to_owned()),
            author_subject: (sequence % 2 == 1).then(|| fixture.principal.subject().to_owned()),
            client_message_id: None,
            content_hash: Some("1".repeat(64)),
            run_id: Some(run_id),
            provider_kind: None,
            provider_model: None,
            protected_preview: (!purged)
                .then(|| serde_json::json!({"preview": format!("msg-{sequence}")})),
            block_count: i64::from(!purged),
            completion_state: "complete".to_owned(),
            finalized_at: Some(finalized_at),
            content_purged_at: already_purged_at,
        },
    )
    .await
    .unwrap();
    let block_id = if purged {
        None
    } else {
        let block_id = Uuid::new_v4();
        AiMessageBlockRecord::insert(
            &fixture.database,
            CreateAiMessageBlockRecordInput {
                id: block_id,
                message_id: msg_id,
                block_index: 0,
                block_kind: "text".to_owned(),
                protected_content: serde_json::json!({"text": format!("block-{sequence}")}),
                byte_count: 10,
                line_count: 1,
            },
        )
        .await
        .unwrap();
        Some(block_id)
    };
    fixture
        .set(
            "graphql_orm_ai_sessions",
            session_id,
            &format!("message_head = {sequence}"),
        )
        .await;
    (msg_id, block_id)
}

async fn seed_context_checkpoint(
    fixture: &PurgeFixture,
    session_id: Uuid,
    through_sequence: i64,
) -> Uuid {
    let checkpoint_id = Uuid::new_v4();
    AiContextCheckpointRecord::insert(
        &fixture.database,
        CreateAiContextCheckpointRecordInput {
            id: checkpoint_id,
            session_id,
            through_sequence,
            source_hash: format!("hash-{through_sequence}-{checkpoint_id}"),
            token_estimate: 16,
            provider_kind: "local_harness".to_owned(),
            provider_model: "purge-test".to_owned(),
            protected_summary: serde_json::json!({"summary": format!("prefix-{through_sequence}")}),
            invalidated_at: None,
        },
    )
    .await
    .unwrap();
    checkpoint_id
}

async fn seed_provider_binding(
    fixture: &PurgeFixture,
    session_id: Uuid,
    state: &str,
    through_message_sequence: i64,
    claimed_run: Option<Uuid>,
) -> Uuid {
    let now = fixture.clock.now().unix_timestamp();
    let binding_id = Uuid::new_v4();
    let claimed = state == "claimed";
    AiProviderSessionBindingRecord::insert(
        &fixture.database,
        CreateAiProviderSessionBindingRecordInput {
            id: binding_id,
            session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
            scope_key: crate::ai_scope_key(&fixture.scope),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            provider_kind: "openai".to_owned(),
            provider_profile_id: "default".to_owned(),
            provider_model: "test-model".to_owned(),
            registration_fingerprint: "a".repeat(64),
            protocol_version: "v1".to_owned(),
            policy_fingerprint: "b".repeat(64),
            cursor_kind: "thread".to_owned(),
            cursor_fingerprint: "c".repeat(64),
            installed_offering_fingerprint: None,
            protected_cursor: Some(serde_json::json!({"ciphertext": "cursor"})),
            through_message_sequence,
            transcript_fingerprint: "d".repeat(64),
            last_run_id: None,
            last_assistant_message_id: None,
            state: state.to_owned(),
            claimed_run_id: claimed.then_some(claimed_run).flatten(),
            claimed_attempt_id: claimed.then(Uuid::new_v4),
            claimed_run_lease_generation: claimed.then_some(1),
            claim_owner: claimed.then(|| "worker".to_owned()),
            claim_generation: 1,
            claim_expires_at: claimed.then_some(now + 600),
            parked_wait_kind: None,
            parked_wait_id: None,
            park_generation: 0,
            parked_source_checkpoint_id: None,
            parked_source_checkpoint_fingerprint: None,
            parked_checkpoint_id: None,
            parked_checkpoint_fingerprint: None,
            parked_continuation_fingerprint: None,
            parked_confirmed_at: None,
            parked_expires_at: None,
            parked_reclaimed_at: None,
            provider_expires_at: None,
            idle_expires_at: now + 86_400 * 10,
            absolute_expires_at: now + 86_400 * 20,
            cleanup_owner: None,
            cleanup_generation: 0,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: 0,
            cleanup_next_attempt_at: None,
            cleanup_reason_code: None,
            provider_absence_observed_at: None,
        },
    )
    .await
    .unwrap();
    binding_id
}

async fn prune_with_limits(
    fixture: &PurgeFixture,
    database: &Database<AiOrmBackend>,
    limits: AiSessionRetentionLimits,
    after: Duration,
) -> (AiSessionRetentionReport, Vec<String>) {
    capture_warnings_during(async {
        let retention = OrmAiSessionRetentionService::new(
            database.clone(),
            Arc::new(FixedClock::new(fixture.clock.now() + after)),
            limits,
        );
        let mut total = AiSessionRetentionReport::default();
        let mut cursor = None;
        loop {
            let page = retention.prune_session_content(cursor).await.unwrap();
            total.sessions_scanned += page.sessions_scanned;
            total.sessions_failed += page.sessions_failed;
            total.sessions_changed += page.sessions_changed;
            total.message_contents_purged += page.message_contents_purged;
            total.message_blocks_deleted += page.message_blocks_deleted;
            total.messages_blocked += page.messages_blocked;
            total.context_checkpoints_invalidated += page.context_checkpoints_invalidated;
            cursor = page.next_session_cursor;
            if cursor.is_none() {
                break;
            }
        }
        total
    })
    .await
}

/// #1593: While row filtering cannot be excluded (ORM row policy hiding a
/// context checkpoint, hiding an active or claimed provider-session binding, or
/// hiding nothing), active/archived message purging waits without purging any
/// message or failing any session, counts only expired messages in
/// `messages_blocked`, and emits the pass-level `orm_row_policy` warning.
/// Once run on an unfiltered handle, expired messages purge together with their
/// covering context checkpoints and idle provider-session bindings.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_message_retention_waits_under_row_policy() {
    let fixture = PurgeFixture::new().await;
    set_message_retention_seconds(&fixture, Some(MESSAGE_RETENTION_SECONDS)).await;
    let expired_at = fixture.clock.now().unix_timestamp();
    let fresh_at = (fixture.clock.now() + LATER).unix_timestamp() - 10;

    // 1. Active session with a context checkpoint hidden under row policy.
    let ctx_session = fixture.open_session().await;
    let ctx_run = seed_closed_run(&fixture, ctx_session, Uuid::new_v4()).await;
    let (ctx_msg, ctx_block) =
        seed_message_with_block(&fixture, ctx_session, ctx_run, 1, expired_at, None).await;
    let ctx_checkpoint = seed_context_checkpoint(&fixture, ctx_session, 1).await;

    // 2. Active session with an `active` provider-session binding hidden under row policy.
    let active_bind_session = fixture.open_session().await;
    let active_bind_run = seed_closed_run(&fixture, active_bind_session, Uuid::new_v4()).await;
    let (active_bind_msg, active_bind_block) = seed_message_with_block(
        &fixture,
        active_bind_session,
        active_bind_run,
        1,
        expired_at,
        None,
    )
    .await;
    let active_binding =
        seed_provider_binding(&fixture, active_bind_session, "active", 1, None).await;

    // 3. Active session with a `claimed` provider-session binding hidden under row policy.
    let claimed_bind_session = fixture.open_session().await;
    let claimed_bind_run = seed_closed_run(&fixture, claimed_bind_session, Uuid::new_v4()).await;
    let (claimed_bind_msg, claimed_bind_block) = seed_message_with_block(
        &fixture,
        claimed_bind_session,
        claimed_bind_run,
        1,
        expired_at,
        None,
    )
    .await;
    let claimed_binding = seed_provider_binding(
        &fixture,
        claimed_bind_session,
        "claimed",
        1,
        Some(claimed_bind_run),
    )
    .await;

    // 4. Active session with nothing hidden (policy still cannot exclude filtering).
    let visible_session = fixture.open_session().await;
    let visible_run = seed_closed_run(&fixture, visible_session, Uuid::new_v4()).await;
    let (visible_msg, visible_block) =
        seed_message_with_block(&fixture, visible_session, visible_run, 1, expired_at, None).await;

    // 5. Archived session with an expired message.
    let archived_session = fixture.open_session().await;
    let archived_run = seed_closed_run(&fixture, archived_session, Uuid::new_v4()).await;
    let (archived_msg, archived_block) = seed_message_with_block(
        &fixture,
        archived_session,
        archived_run,
        1,
        expired_at,
        None,
    )
    .await;
    fixture
        .set(
            "graphql_orm_ai_sessions",
            archived_session,
            "state = 'archived', deleted_at = NULL",
        )
        .await;

    // 6. Control active session with only a fresh (unexpired) message.
    let fresh_session = fixture.open_session().await;
    let fresh_run = seed_closed_run(&fixture, fresh_session, Uuid::new_v4()).await;
    let (fresh_msg, _) =
        seed_message_with_block(&fixture, fresh_session, fresh_run, 1, fresh_at, None).await;

    // Pass A: ORM row policy hides the context checkpoint and both bindings.
    let hidden = HiddenRows::default();
    hidden.hide("AiContextCheckpointRecord", ctx_checkpoint);
    hidden.hide("AiProviderSessionBindingRecord", active_binding);
    hidden.hide("AiProviderSessionBindingRecord", claimed_binding);
    let (report_hidden, logs_hidden) = prune_with_limits(
        &fixture,
        &hidden.guard(&fixture.database),
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(report_hidden.sessions_failed, 0, "{report_hidden:?}");
    assert_eq!(
        report_hidden.message_contents_purged, 0,
        "row policy must not purge active/archived messages: {report_hidden:?}"
    );
    assert_eq!(
        report_hidden.context_checkpoints_invalidated, 0,
        "{report_hidden:?}"
    );
    assert_eq!(
        report_hidden.messages_blocked, 5,
        "only the 5 expired messages (not the fresh control) should count as blocked: {report_hidden:?}"
    );
    assert!(
        logs_hidden
            .iter()
            .any(|line| line.contains("orm_row_policy")
                && line.contains("cannot exclude row filtering")),
        "pass must emit orm_row_policy warning: {logs_hidden:?}"
    );

    // Every expired message, block, context checkpoint, and binding stays untouched.
    for (msg_id, block_id) in [
        (ctx_msg, ctx_block),
        (active_bind_msg, active_bind_block),
        (claimed_bind_msg, claimed_bind_block),
        (visible_msg, visible_block),
        (archived_msg, archived_block),
    ] {
        let msg = AiMessageRecord::find_by_id(&fixture.database, &msg_id)
            .await
            .unwrap()
            .unwrap();
        assert!(msg.content_purged_at.is_none());
        assert!(msg.protected_preview.is_some());
        assert_eq!(msg.block_count, 1);
        assert!(
            AiMessageBlockRecord::find_by_id(&fixture.database, &block_id.unwrap())
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &ctx_checkpoint)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &active_binding)
            .await
            .unwrap()
            .unwrap()
            .state,
        "active"
    );
    assert_eq!(
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &claimed_binding)
            .await
            .unwrap()
            .unwrap()
            .state,
        "claimed"
    );

    // Pass B: ORM row policy hiding nothing still blocks expired messages cleanly.
    let policy_nothing = HiddenRows::default();
    let (report_nothing, logs_nothing) = prune_with_limits(
        &fixture,
        &policy_nothing.guard(&fixture.database),
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(report_nothing.sessions_failed, 0, "{report_nothing:?}");
    assert_eq!(
        report_nothing.message_contents_purged, 0,
        "row policy hiding nothing must still wait: {report_nothing:?}"
    );
    assert_eq!(report_nothing.messages_blocked, 5, "{report_nothing:?}");
    assert!(
        logs_nothing
            .iter()
            .any(|line| line.contains("orm_row_policy"))
    );

    // Pass C: Unfiltered handle purges the 4 eligible expired messages, deletes the
    // covering context checkpoint, retires the active provider binding, and keeps
    // the claimed-binding message blocked and the fresh message untouched.
    let (report_unfiltered, _) = prune_with_limits(
        &fixture,
        &fixture.database,
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(
        report_unfiltered.sessions_failed, 0,
        "{report_unfiltered:?}"
    );
    assert_eq!(
        report_unfiltered.message_contents_purged, 4,
        "{report_unfiltered:?}"
    );
    assert_eq!(
        report_unfiltered.context_checkpoints_invalidated, 1,
        "{report_unfiltered:?}"
    );
    assert_eq!(
        report_unfiltered.messages_blocked, 1,
        "{report_unfiltered:?}"
    );

    for msg_id in [ctx_msg, active_bind_msg, visible_msg, archived_msg] {
        let msg = AiMessageRecord::find_by_id(&fixture.database, &msg_id)
            .await
            .unwrap()
            .unwrap();
        assert!(msg.content_purged_at.is_some());
        assert!(msg.protected_preview.is_none());
        assert_eq!(msg.block_count, 0);
    }
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &ctx_checkpoint)
            .await
            .unwrap()
            .is_none(),
        "covering context checkpoint must be deleted with its purged message"
    );
    let retired = AiProviderSessionBindingRecord::find_by_id(&fixture.database, &active_binding)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retired.state, "cleanup_required");
    assert_eq!(
        retired.cleanup_reason_code.as_deref(),
        Some("provider_session_content_purged")
    );
    assert!(
        AiMessageRecord::find_by_id(&fixture.database, &claimed_bind_msg)
            .await
            .unwrap()
            .unwrap()
            .content_purged_at
            .is_none(),
        "claimed provider thread must keep its covered message intact"
    );
    assert_eq!(
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &claimed_binding)
            .await
            .unwrap()
            .unwrap()
            .state,
        "claimed"
    );
    assert!(
        AiMessageRecord::find_by_id(&fixture.database, &fresh_msg)
            .await
            .unwrap()
            .unwrap()
            .content_purged_at
            .is_none(),
        "fresh control message must stay unpurged"
    );
}

/// #1593 repair path: an unfiltered pass finds and deletes context-checkpoint
/// summaries left behind over already-purged messages by an earlier filtered
/// pass (both when `message_retention_seconds` is enabled and when it is
/// disabled), drains at most `maximum_context_checkpoints_per_session` covering
/// checkpoints per pass in descending `through_sequence` order without
/// incrementing `messages_blocked`, and keeps checkpoints strictly before the
/// earliest purged message intact.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_unfiltered_pass_repairs_leftover_context_checkpoints_on_active_session() {
    let fixture = PurgeFixture::new().await;
    set_message_retention_seconds(&fixture, Some(MESSAGE_RETENTION_SECONDS)).await;
    let purged_at = fixture.clock.now().unix_timestamp();
    let fresh_at = (fixture.clock.now() + LATER).unix_timestamp() - 10;

    // Session A: message 1 already purged, message 2 fresh, leftover checkpoints at 1 and 2.
    let session_a = fixture.open_session().await;
    let run_a = seed_closed_run(&fixture, session_a, Uuid::new_v4()).await;
    let _ =
        seed_message_with_block(&fixture, session_a, run_a, 1, purged_at, Some(purged_at)).await;
    let _ = seed_message_with_block(&fixture, session_a, run_a, 2, fresh_at, None).await;
    let cp_a1 = seed_context_checkpoint(&fixture, session_a, 1).await;
    let cp_a2 = seed_context_checkpoint(&fixture, session_a, 2).await;

    // Session B: message 1 unpurged & fresh, message 2 already purged;
    // checkpoint at 1 covers only unpurged message 1 (must stay),
    // checkpoint at 2 covers purged message 2 (must be deleted).
    let session_b = fixture.open_session().await;
    let run_b = seed_closed_run(&fixture, session_b, Uuid::new_v4()).await;
    let _ = seed_message_with_block(&fixture, session_b, run_b, 1, fresh_at, None).await;
    let _ =
        seed_message_with_block(&fixture, session_b, run_b, 2, purged_at, Some(purged_at)).await;
    let cp_b1 = seed_context_checkpoint(&fixture, session_b, 1).await;
    let cp_b2 = seed_context_checkpoint(&fixture, session_b, 2).await;

    // 1. On a filtered handle, repair must not run.
    let policy = HiddenRows::default();
    let (filtered, _) = prune_with_limits(
        &fixture,
        &policy.guard(&fixture.database),
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(filtered.sessions_failed, 0, "{filtered:?}");
    assert_eq!(filtered.context_checkpoints_invalidated, 0, "{filtered:?}");
    for cp in [cp_a1, cp_a2, cp_b1, cp_b2] {
        assert!(
            AiContextCheckpointRecord::find_by_id(&fixture.database, &cp)
                .await
                .unwrap()
                .is_some()
        );
    }

    // 2. Even if `message_retention_seconds` is disabled (`None`), an unfiltered
    //    pass with maximum_context_checkpoints = 1 drains at most 1 covering
    //    checkpoint per session per pass in descending `through_sequence` order
    //    (children before parents) without falsely reporting `messages_blocked`.
    //    Pass 1 removes `cp_a2` (session A) and `cp_b2` (session B), leaving
    //    `cp_a1` for pass 2 and keeping non-covering `cp_b1` intact.
    set_message_retention_seconds(&fixture, None).await;
    let tight_limits =
        AiSessionRetentionLimits::new_with_context_checkpoints(10, 100, 1, 100, 100).unwrap();
    let (pass1, _) = prune_with_limits(&fixture, &fixture.database, tight_limits, LATER).await;
    assert_eq!(pass1.sessions_failed, 0, "{pass1:?}");
    assert_eq!(pass1.sessions_changed, 2, "{pass1:?}");
    assert_eq!(pass1.messages_blocked, 0, "{pass1:?}");
    assert_eq!(
        pass1.context_checkpoints_invalidated, 2,
        "pass 1 must delete cp_a2 and cp_b2 under limit=1: {pass1:?}"
    );
    for gone in [cp_a2, cp_b2] {
        assert!(
            AiContextCheckpointRecord::find_by_id(&fixture.database, &gone)
                .await
                .unwrap()
                .is_none(),
            "highest covering checkpoint {gone} must be deleted first"
        );
    }
    for remaining in [cp_a1, cp_b1] {
        assert!(
            AiContextCheckpointRecord::find_by_id(&fixture.database, &remaining)
                .await
                .unwrap()
                .is_some(),
            "checkpoint {remaining} must remain after pass 1"
        );
    }

    // 3. Pass 2 finishes draining the remaining covering checkpoint `cp_a1`
    //    while keeping non-covering `cp_b1` intact.
    let (pass2, _) = prune_with_limits(&fixture, &fixture.database, tight_limits, LATER).await;
    assert_eq!(pass2.sessions_failed, 0, "{pass2:?}");
    assert_eq!(pass2.sessions_changed, 1, "{pass2:?}");
    assert_eq!(pass2.messages_blocked, 0, "{pass2:?}");
    assert_eq!(
        pass2.context_checkpoints_invalidated, 1,
        "pass 2 must delete remaining covering cp_a1: {pass2:?}"
    );
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &cp_a1)
            .await
            .unwrap()
            .is_none(),
        "leftover checkpoint cp_a1 covering a purged message must be deleted"
    );
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &cp_b1)
            .await
            .unwrap()
            .is_some(),
        "checkpoint strictly before the earliest purged message must stay intact"
    );

    // 4. Subsequent pass is a clean noop.
    let (replay, _) = prune_with_limits(
        &fixture,
        &fixture.database,
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(replay.sessions_failed, 0, "{replay:?}");
    assert_eq!(replay.sessions_changed, 0, "{replay:?}");
    assert_eq!(replay.context_checkpoints_invalidated, 0, "{replay:?}");
    assert_eq!(replay.messages_blocked, 0, "{replay:?}");
}

/// #1593 (pre-cutoff deleting session): a `deleting` session whose
/// `deleted_content_purge_seconds` cutoff has not elapsed yet uses the
/// age-based `message_retention_seconds` path, so while row filtering cannot be
/// excluded it must also wait without purging messages around hidden context
/// checkpoints or provider-session bindings.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_pre_cutoff_deleting_message_retention_waits_under_row_policy() {
    let fixture = PurgeFixture::new().await;
    set_message_retention_seconds(&fixture, Some(MESSAGE_RETENTION_SECONDS)).await;
    set_deleted_content_purge_seconds(&fixture, 86_400 * 30).await;
    let expired_at = fixture.clock.now().unix_timestamp();

    let session = fixture.open_session().await;
    let run = seed_closed_run(&fixture, session, Uuid::new_v4()).await;
    let (msg, block) = seed_message_with_block(&fixture, session, run, 1, expired_at, None).await;
    let cp = seed_context_checkpoint(&fixture, session, 1).await;
    let binding = seed_provider_binding(&fixture, session, "active", 1, None).await;
    fixture.delete_session(session).await;

    // Under a row policy hiding the covering checkpoint and provider binding,
    // the pre-cutoff deleting session waits and mutates nothing.
    let hidden = HiddenRows::default();
    hidden.hide("AiContextCheckpointRecord", cp);
    hidden.hide("AiProviderSessionBindingRecord", binding);
    let (filtered, logs) = prune_with_limits(
        &fixture,
        &hidden.guard(&fixture.database),
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(filtered.sessions_failed, 0, "{filtered:?}");
    assert_eq!(filtered.message_contents_purged, 0, "{filtered:?}");
    assert_eq!(filtered.context_checkpoints_invalidated, 0, "{filtered:?}");
    assert_eq!(filtered.messages_blocked, 1, "{filtered:?}");
    assert!(
        logs.iter()
            .any(|line| line.contains("orm_row_policy")
                && line.contains("cannot exclude row filtering")),
        "expected orm_row_policy warning: {logs:?}"
    );
    assert_eq!(fixture.session_state(session).await, "deleting");
    let msg_during = AiMessageRecord::find_by_id(&fixture.database, &msg)
        .await
        .unwrap()
        .unwrap();
    assert!(msg_during.content_purged_at.is_none());
    assert!(
        AiMessageBlockRecord::find_by_id(&fixture.database, &block.unwrap())
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &cp)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding)
            .await
            .unwrap()
            .unwrap()
            .state,
        "active"
    );

    // On an unfiltered handle before the deletion cutoff, age-based retention
    // purges the message, deletes the covering checkpoint, and retires the
    // binding (for deletion), while keeping the session in `deleting`.
    let (unfiltered, _) = prune_with_limits(
        &fixture,
        &fixture.database,
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(unfiltered.sessions_failed, 0, "{unfiltered:?}");
    assert_eq!(unfiltered.message_contents_purged, 1, "{unfiltered:?}");
    assert_eq!(
        unfiltered.context_checkpoints_invalidated, 1,
        "{unfiltered:?}"
    );
    assert_eq!(unfiltered.messages_blocked, 0, "{unfiltered:?}");
    assert_eq!(fixture.session_state(session).await, "deleting");
    assert!(
        AiMessageRecord::find_by_id(&fixture.database, &msg)
            .await
            .unwrap()
            .unwrap()
            .content_purged_at
            .is_some()
    );
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &cp)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding)
            .await
            .unwrap()
            .unwrap()
            .state,
        "cleanup_required"
    );
}

/// #1593 finding 1: a session with more non-covering checkpoints (below the
/// earliest purged message) than `maximum_context_checkpoints_per_session`
/// must NOT report `messages_blocked` or reload all checkpoints—neither with
/// `message_retention_seconds = None` nor with it enabled—and adding a single
/// covering checkpoint above them must still repair cleanly under the limit.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_non_covering_checkpoints_over_limit_never_block_repair() {
    use graphql_orm::graphql::orm::PaginationConfig;

    let fixture = PurgeFixture::new().await;
    set_message_retention_seconds(&fixture, None).await;
    let now = fixture.clock.now().unix_timestamp();
    let fresh_at = (fixture.clock.now() + LATER).unix_timestamp() - 10;

    let session = fixture.open_session().await;
    let run = seed_closed_run(&fixture, session, Uuid::new_v4()).await;
    let _ = seed_message_with_block(&fixture, session, run, 1, fresh_at, None).await;
    let _ = seed_message_with_block(&fixture, session, run, 2, fresh_at, None).await;
    let _ = seed_message_with_block(&fixture, session, run, 3, now, Some(now)).await;
    let cp1 = seed_context_checkpoint(&fixture, session, 1).await;
    let cp2 = seed_context_checkpoint(&fixture, session, 2).await;

    let tight =
        AiSessionRetentionLimits::new_with_context_checkpoints(10, 100, 1, 100, 100).unwrap();

    // 1. With message retention disabled and 2 non-covering checkpoints > limit 1,
    //    consecutive unfiltered passes must report 0 blocked and 0 changes.
    for pass in 0..3 {
        let (report, _) = prune_with_limits(&fixture, &fixture.database, tight, LATER).await;
        assert_eq!(report.sessions_failed, 0, "pass={pass}: {report:?}");
        assert_eq!(
            report.messages_blocked, 0,
            "non-covering checkpoints over limit must never report messages_blocked (pass={pass}): {report:?}"
        );
        assert_eq!(
            report.context_checkpoints_invalidated, 0,
            "pass={pass}: {report:?}"
        );
        assert_eq!(report.sessions_changed, 0, "pass={pass}: {report:?}");
    }

    // 2. With message retention enabled (messages 1 & 2 fresh), still 0 blocked.
    set_message_retention_seconds(&fixture, Some(MESSAGE_RETENTION_SECONDS)).await;
    let (enabled_report, _) = prune_with_limits(&fixture, &fixture.database, tight, LATER).await;
    assert_eq!(enabled_report.sessions_failed, 0, "{enabled_report:?}");
    assert_eq!(enabled_report.messages_blocked, 0, "{enabled_report:?}");
    assert_eq!(
        enabled_report.context_checkpoints_invalidated, 0,
        "{enabled_report:?}"
    );

    // 3. Adding one covering checkpoint at sequence 3 alongside the 2 non-covering
    //    checkpoints still repairs checkpoint 3 cleanly even with limit = 1.
    set_message_retention_seconds(&fixture, None).await;
    let cp3 = seed_context_checkpoint(&fixture, session, 3).await;
    let (repaired_one, _) = prune_with_limits(&fixture, &fixture.database, tight, LATER).await;
    assert_eq!(repaired_one.sessions_failed, 0, "{repaired_one:?}");
    assert_eq!(repaired_one.messages_blocked, 0, "{repaired_one:?}");
    assert_eq!(
        repaired_one.context_checkpoints_invalidated, 1,
        "{repaired_one:?}"
    );
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &cp3)
            .await
            .unwrap()
            .is_none(),
        "covering checkpoint 3 must be deleted"
    );
    for kept in [cp1, cp2] {
        assert!(
            AiContextCheckpointRecord::find_by_id(&fixture.database, &kept)
                .await
                .unwrap()
                .is_some(),
            "non-covering checkpoint {kept} must remain intact"
        );
    }

    // 4. Multi-page constant-size paging: 4 covering checkpoints with page size 2
    //    and limit 5 all delete cleanly in one pass while keeping cp1 and cp2.
    let _ = seed_message_with_block(&fixture, session, run, 4, fresh_at, None).await;
    let _ = seed_message_with_block(&fixture, session, run, 5, fresh_at, None).await;
    let _ = seed_message_with_block(&fixture, session, run, 6, fresh_at, None).await;
    let cp3b = seed_context_checkpoint(&fixture, session, 3).await;
    let cp4 = seed_context_checkpoint(&fixture, session, 4).await;
    let cp5 = seed_context_checkpoint(&fixture, session, 5).await;
    let cp6 = seed_context_checkpoint(&fixture, session, 6).await;
    let paged_db = fixture
        .database
        .clone()
        .with_pagination_config(PaginationConfig::explicit_only(2));
    let multi_limits =
        AiSessionRetentionLimits::new_with_context_checkpoints(10, 100, 5, 100, 100).unwrap();
    let (paged_report, _) = prune_with_limits(&fixture, &paged_db, multi_limits, LATER).await;
    assert_eq!(paged_report.sessions_failed, 0, "{paged_report:?}");
    assert_eq!(paged_report.messages_blocked, 0, "{paged_report:?}");
    assert_eq!(
        paged_report.context_checkpoints_invalidated, 4,
        "{paged_report:?}"
    );
    for gone in [cp3b, cp4, cp5, cp6] {
        assert!(
            AiContextCheckpointRecord::find_by_id(&fixture.database, &gone)
                .await
                .unwrap()
                .is_none()
        );
    }
    for kept in [cp1, cp2] {
        assert!(
            AiContextCheckpointRecord::find_by_id(&fixture.database, &kept)
                .await
                .unwrap()
                .is_some()
        );
    }
}

/// #1593 (real PostgreSQL RLS): when real PostgreSQL row-level security hides
/// an active session's context checkpoint or provider-session binding from a
/// non-superuser retention role without `BYPASSRLS` (and without any ORM row
/// policy), active-session message purging waits without purging the message,
/// logs `database_row_security`, and settles both once RLS is inactive.
#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "uses test-owned disposable PostgreSQL container"]
async fn database_parity_postgres_rls_active_message_retention_waits_and_recovers() {
    use graphql_orm::WriteBackend as _;

    let fixture = PurgeFixture::new().await;
    set_message_retention_seconds(&fixture, Some(MESSAGE_RETENTION_SECONDS)).await;
    let expired_at = fixture.clock.now().unix_timestamp();
    let fresh_at = (fixture.clock.now() + LATER).unix_timestamp() - 10;

    // 1. Active session with an expired message and a covering context checkpoint.
    let ctx_session = fixture.open_session().await;
    let ctx_run = seed_closed_run(&fixture, ctx_session, Uuid::new_v4()).await;
    let (ctx_msg, ctx_block) =
        seed_message_with_block(&fixture, ctx_session, ctx_run, 1, expired_at, None).await;
    let ctx_checkpoint = seed_context_checkpoint(&fixture, ctx_session, 1).await;

    // 2. Active session with an expired message and an active provider-session binding.
    let bind_session = fixture.open_session().await;
    let bind_run = seed_closed_run(&fixture, bind_session, Uuid::new_v4()).await;
    let (bind_msg, bind_block) =
        seed_message_with_block(&fixture, bind_session, bind_run, 1, expired_at, None).await;
    let binding_id = seed_provider_binding(&fixture, bind_session, "active", 1, None).await;

    // 3. Control active session with only a fresh (unexpired) message.
    let fresh_session = fixture.open_session().await;
    let fresh_run = seed_closed_run(&fixture, fresh_session, Uuid::new_v4()).await;
    let (fresh_msg, _) =
        seed_message_with_block(&fixture, fresh_session, fresh_run, 1, fresh_at, None).await;

    let pool = fixture.database.pool();
    for statement in [
        "CREATE ROLE ai_rls_active_msg LOGIN PASSWORD 'pw' NOSUPERUSER NOBYPASSRLS",
        "GRANT USAGE ON SCHEMA public TO ai_rls_active_msg",
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ai_rls_active_msg",
        "ALTER TABLE graphql_orm_ai_context_checkpoints ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE graphql_orm_ai_provider_session_bindings ENABLE ROW LEVEL SECURITY",
    ] {
        AiOrmBackend::execute_with_binds(pool, statement, &[])
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    let role_url = fixture._server.connection_url().replacen(
        &format!("{}:{}@", fixture._server.user, fixture._server.password),
        "ai_rls_active_msg:pw@",
        1,
    );
    let role_db = Database::<AiOrmBackend>::connect_postgres(role_url)
        .await
        .expect("RLS worker role should connect");
    assert!(
        role_db.row_policy().is_none(),
        "this test exercises real PostgreSQL RLS with no ORM row policy"
    );

    let (rls_report, rls_logs) = prune_with_limits(
        &fixture,
        &role_db,
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(rls_report.sessions_failed, 0, "{rls_report:?}");
    assert_eq!(
        rls_report.message_contents_purged, 0,
        "PostgreSQL RLS must prevent purging active messages: {rls_report:?}"
    );
    assert_eq!(
        rls_report.context_checkpoints_invalidated, 0,
        "{rls_report:?}"
    );
    assert_eq!(
        rls_report.messages_blocked, 2,
        "only the 2 expired active messages should count as blocked: {rls_report:?}"
    );
    assert!(
        rls_logs
            .iter()
            .any(|line| line.contains("database_row_security")
                && line.contains("cannot exclude row filtering")),
        "RLS pass must log database_row_security warning: {rls_logs:?}"
    );

    // Messages, blocks, context checkpoint, and provider binding remain intact.
    for (msg_id, block_id) in [(ctx_msg, ctx_block), (bind_msg, bind_block)] {
        let msg = AiMessageRecord::find_by_id(&fixture.database, &msg_id)
            .await
            .unwrap()
            .unwrap();
        assert!(msg.content_purged_at.is_none());
        assert!(msg.protected_preview.is_some());
        assert_eq!(msg.block_count, 1);
        assert!(
            AiMessageBlockRecord::find_by_id(&fixture.database, &block_id.unwrap())
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &ctx_checkpoint)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "active"
    );

    // Disable RLS: the same worker role now sees filtering excluded and settles
    // both expired messages, the covering context checkpoint, and the provider binding.
    for statement in [
        "ALTER TABLE graphql_orm_ai_context_checkpoints DISABLE ROW LEVEL SECURITY",
        "ALTER TABLE graphql_orm_ai_provider_session_bindings DISABLE ROW LEVEL SECURITY",
    ] {
        AiOrmBackend::execute_with_binds(pool, statement, &[])
            .await
            .unwrap();
    }
    let (after_report, _) = prune_with_limits(
        &fixture,
        &role_db,
        AiSessionRetentionLimits::default(),
        LATER,
    )
    .await;
    assert_eq!(after_report.sessions_failed, 0, "{after_report:?}");
    assert_eq!(after_report.message_contents_purged, 2, "{after_report:?}");
    assert_eq!(
        after_report.context_checkpoints_invalidated, 1,
        "{after_report:?}"
    );
    assert_eq!(after_report.messages_blocked, 0, "{after_report:?}");

    for msg_id in [ctx_msg, bind_msg] {
        let msg = AiMessageRecord::find_by_id(&fixture.database, &msg_id)
            .await
            .unwrap()
            .unwrap();
        assert!(msg.content_purged_at.is_some());
        assert!(msg.protected_preview.is_none());
        assert_eq!(msg.block_count, 0);
    }
    assert!(
        AiContextCheckpointRecord::find_by_id(&fixture.database, &ctx_checkpoint)
            .await
            .unwrap()
            .is_none()
    );
    let retired = AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retired.state, "cleanup_required");
    assert_eq!(
        retired.cleanup_reason_code.as_deref(),
        Some("provider_session_content_purged")
    );
    assert!(
        AiMessageRecord::find_by_id(&fixture.database, &fresh_msg)
            .await
            .unwrap()
            .unwrap()
            .content_purged_at
            .is_none()
    );
}
