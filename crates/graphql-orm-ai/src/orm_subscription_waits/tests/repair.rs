//! Waits that close completely, and the repair for those that earlier versions
//! closed in part.
use super::*;
use crate::hidden_rows_test_policy::HiddenRows;
#[cfg(not(feature = "_mssql"))]
use crate::persistence::{AiRetentionPolicyRecord, CreateAiRetentionPolicyRecordInput};
use crate::persistence::{
    AiRunStepRecord, AiToolCallRecord, UpdateAiSessionRecordInput,
    UpdateAiSubscriptionWaiterRecordInput,
};
use graphql_orm::graphql::orm::{OrmBackend, SqlValue, WriteBackend};

const REASON: &str = "subscription_wait_graph_invalid";

/// The linked rows of one registered wait.
struct Graph {
    waiter: AiSubscriptionWaiterRecord,
    run: Option<AiRunRecord>,
    call: Option<AiToolCallRecord>,
    step: Option<AiRunStepRecord>,
}

impl Graph {
    async fn load(fixture: &WaitFixture, waiter_id: Uuid) -> Self {
        let waiter = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &waiter_id)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
        Self {
            run: AiRunRecord::find_by_id(&fixture.database, &waiter.run_id)
                .await
                .expect("run loads"),
            call: AiToolCallRecord::find_by_id(&fixture.database, &waiter.tool_call_id)
                .await
                .expect("call loads"),
            step: AiRunStepRecord::find_by_id(&fixture.database, &waiter.tool_call_id)
                .await
                .expect("step loads"),
            waiter,
        }
    }

    /// The states of the waiter, the run, the call and the step.
    fn states(&self) -> [Option<&str>; 4] {
        [
            Some(self.waiter.state.as_str()),
            self.run.as_ref().map(|row| row.state.as_str()),
            self.call.as_ref().map(|row| row.state.as_str()),
            self.step.as_ref().map(|row| row.state.as_str()),
        ]
    }

    fn versions(&self) -> [Option<i64>; 4] {
        [
            Some(self.waiter.row_version),
            self.run.as_ref().map(|row| row.row_version),
            self.call.as_ref().map(|row| row.row_version),
            self.step.as_ref().map(|row| row.row_version),
        ]
    }

    /// Asserts that nothing of this wait is left open.
    fn assert_closed(&self, context: &str) {
        assert_eq!(self.waiter.state, "recovery_required", "{context}");
        if let Some(run) = &self.run {
            assert_eq!(run.state, "recovery_required", "{context}");
            assert_eq!(run.error_code.as_deref(), Some(REASON), "{context}");
        }
        if let Some(call) = &self.call {
            assert_eq!(call.state, "recovery_required", "{context}");
            assert!(call.completed_at.is_some(), "{context}");
        }
        if let Some(step) = &self.step {
            assert_eq!(step.state, "recovery_required", "{context}");
            assert!(step.finished_at.is_some(), "{context}");
        }
    }
}

const ALL_WAITING: [Option<&str>; 4] = [
    Some("waiting"),
    Some("waiting_subscription"),
    Some("waiting_subscription"),
    Some("waiting_subscription"),
];

async fn execute(fixture: &WaitFixture, statement: &str, binds: &[SqlValue]) {
    AiOrmBackend::execute_with_binds(fixture.database.pool(), statement, binds)
        .await
        .unwrap_or_else(|error| panic!("{statement}: {error}"));
}

async fn delete_row(fixture: &WaitFixture, table: &str, id: Uuid) {
    execute(
        fixture,
        &format!(
            "DELETE FROM {table} WHERE id = {}",
            AiOrmBackend::placeholder(1)
        ),
        &[SqlValue::Uuid(id)],
    )
    .await;
}

/// Deletes `session_id` and runs retention until it is finalized, or gives up
/// after a bounded number of passes.
#[cfg(not(feature = "_mssql"))]
pub(super) async fn delete_and_purge(
    fixture: &WaitFixture,
    session_id: Uuid,
    after_delete: impl AsyncFnOnce(&WaitFixture),
) -> bool {
    let policies = AiRetentionPolicyRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .expect("retention policies load");
    if policies.is_empty() {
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
        .expect("retention policy inserts");
    }
    AiSessionRecord::update_by_id(
        &fixture.database,
        &session_id,
        UpdateAiSessionRecordInput {
            state: Some("deleting".to_owned()),
            deleted_at: Some(Some(TEST_NOW - 120)),
            ..Default::default()
        },
    )
    .await
    .expect("session deletion state updates")
    .expect("session remains");
    after_delete(fixture).await;
    let retention = crate::OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiSessionRetentionLimits::default(),
    );
    for _ in 0..16 {
        let report = crate::AiSessionRetentionService::prune_session_content(&retention, None)
            .await
            .expect("bounded retention pass succeeds");
        assert_eq!(report.sessions_failed, 0, "{report:?}");
        let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
            .await
            .expect("session loads")
            .expect("redacted session shell remains");
        if session.state == "deleted" {
            return true;
        }
    }
    false
}

/// A wait whose counters are invalid can never be claimed. All of it closes
/// together, so nothing is left that would keep the session from being purged.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_wait_with_malformed_counters_closes_completely() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let waiter_id = registered.waiter_id().0;
    let open = Graph::load(&fixture, waiter_id).await;
    AiSubscriptionWaiterRecord::update_by_id(
        &fixture.database,
        &waiter_id,
        UpdateAiSubscriptionWaiterRecordInput {
            events_examined: Some(open.waiter.maximum_events + 1),
            ..Default::default()
        },
    )
    .await
    .expect("waiter updates")
    .expect("waiter exists");

    // A step that cannot be read keeps all of it open, the call included.
    let rows = HiddenRows::default();
    rows.hide("AiRunStepRecord", registered.tool_call_id().0);
    let filtered = fixture.service_on(
        rows.guard(&fixture.database),
        AiSubscriptionWaitLimits::default(),
    );
    for _ in 0..2 {
        assert!(matches!(
            filtered.claim_next("hidden-step-worker").await,
            Err(AiError::PersistenceFailed)
        ));
    }
    let kept = Graph::load(&fixture, waiter_id).await;
    assert_eq!(kept.states(), ALL_WAITING);
    assert_eq!(kept.versions()[1..], open.versions()[1..]);

    // So does a run that cannot be read.
    rows.show_all();
    rows.hide("AiRunRecord", registered.run_id().0);
    assert!(matches!(
        filtered.claim_next("hidden-run-worker").await,
        Err(AiError::PersistenceFailed)
    ));
    let kept = Graph::load(&fixture, waiter_id).await;
    assert_eq!(kept.states(), ALL_WAITING);

    assert!(
        fixture
            .service
            .claim_next("malformed-counter-worker")
            .await
            .expect("claim should succeed")
            .is_none()
    );
    let closed = Graph::load(&fixture, waiter_id).await;
    assert!(closed.run.is_some() && closed.call.is_some() && closed.step.is_some());
    closed.assert_closed("malformed counters");
    #[cfg(not(feature = "_mssql"))]
    assert!(delete_and_purge(&fixture, closed.waiter.session_id, async |_| {}).await);
}

/// Whichever linked row is gone, everything that is left closes. SQL Server
/// cannot tell that it is gone, so there the wait stays open.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_wait_with_a_deleted_row_closes_what_is_left() {
    for (table, entity) in [
        ("graphql_orm_ai_sessions", 0),
        ("graphql_orm_ai_runs", 1),
        ("graphql_orm_ai_tool_calls", 2),
        ("graphql_orm_ai_run_steps", 3),
    ] {
        let fixture = wait_fixture().await;
        let registered = fixture.register().await;
        let waiter_id = registered.waiter_id().0;
        let open = Graph::load(&fixture, waiter_id).await;
        let id = match entity {
            0 => open.waiter.session_id,
            1 => open.waiter.run_id,
            _ => open.waiter.tool_call_id,
        };
        delete_row(&fixture, table, id).await;
        if entity == 3 {
            // The step matters only once the wait closes for another reason.
            AiSubscriptionWaiterRecord::update_by_id(
                &fixture.database,
                &waiter_id,
                UpdateAiSubscriptionWaiterRecordInput {
                    events_examined: Some(-1),
                    ..Default::default()
                },
            )
            .await
            .expect("waiter updates")
            .expect("waiter exists");
        }
        let claimed = fixture.service.claim_next("deleted-row-worker").await;
        let after = Graph::load(&fixture, waiter_id).await;
        if cfg!(feature = "_mssql") {
            assert!(
                matches!(claimed, Err(AiError::PersistenceFailed)),
                "{table}"
            );
            let mut expected = ALL_WAITING;
            if entity > 0 {
                expected[entity] = None;
            }
            assert_eq!(after.states(), expected, "{table}");
        } else {
            assert!(claimed.expect("claim should succeed").is_none(), "{table}");
            after.assert_closed(table);
        }
    }
}

/// Closing a waiter never touches a call or step of another run, nor one that
/// is doing something else or has already finished.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_closing_a_waiter_leaves_foreign_and_busy_rows_alone() {
    const CALLS: &str = "graphql_orm_ai_tool_calls";
    const STEPS: &str = "graphql_orm_ai_run_steps";
    const RUNS: &str = "graphql_orm_ai_runs";
    let fixture = wait_fixture().await;
    let other = fixture.register().await;
    let other_run = other.run_id().0;
    // It must not be claimed itself.
    fixture
        .service
        .claim_next("other-wait-worker")
        .await
        .expect("claim should succeed")
        .expect("the other wait should be claimed");
    let foreign = || ("run_id", SqlValue::Uuid(other_run));
    let busy = || ("state", SqlValue::String("executing".to_owned()));
    // What is written, what is deleted, and whether the call and the step
    // stay as they are.
    for (context, writes, deleted, kept) in [
        ("foreign call", vec![(CALLS, foreign())], None, [true, true]),
        (
            "foreign call of a missing run",
            vec![(CALLS, foreign())],
            Some(RUNS),
            [true, true],
        ),
        (
            "busy call",
            vec![(CALLS, busy()), (STEPS, busy())],
            None,
            [true, true],
        ),
        (
            "finished call",
            vec![(CALLS, ("completed_at", SqlValue::Int(TEST_NOW - 5)))],
            None,
            [true, true],
        ),
        (
            "call of a run that does not wait",
            vec![(RUNS, ("state", SqlValue::String("running".to_owned())))],
            None,
            [true, true],
        ),
        (
            "foreign step",
            vec![(STEPS, foreign())],
            None,
            [false, true],
        ),
        ("busy step", vec![(STEPS, busy())], None, [false, true]),
        (
            "foreign step without its call",
            vec![(STEPS, foreign())],
            Some(CALLS),
            [false, true],
        ),
        (
            "busy step without its call",
            vec![(STEPS, busy())],
            Some(CALLS),
            [false, true],
        ),
    ] {
        // SQL Server never proves that a deleted row is gone.
        if cfg!(feature = "_mssql") && deleted.is_some() {
            continue;
        }
        let waiter_id = fixture.register().await.waiter_id().0;
        let open = Graph::load(&fixture, waiter_id).await;
        execute(
            &fixture,
            &format!(
                "UPDATE graphql_orm_ai_subscription_waiters \
                 SET events_examined = -1 WHERE id = {}",
                AiOrmBackend::placeholder(1)
            ),
            &[SqlValue::Uuid(waiter_id)],
        )
        .await;
        let row_id = |table: &str| {
            if table == RUNS {
                open.waiter.run_id
            } else {
                open.waiter.tool_call_id
            }
        };
        for (table, (column, value)) in writes {
            execute(
                &fixture,
                &format!(
                    "UPDATE {table} SET {column} = {} WHERE id = {}",
                    AiOrmBackend::placeholder(1),
                    AiOrmBackend::placeholder(2)
                ),
                &[value, SqlValue::Uuid(row_id(table))],
            )
            .await;
        }
        if let Some(table) = deleted {
            delete_row(&fixture, table, row_id(table)).await;
        }
        let before = Graph::load(&fixture, waiter_id).await;
        assert!(
            fixture
                .service
                .claim_next("guarded-worker")
                .await
                .expect("claim should succeed")
                .is_none(),
            "{context}"
        );
        let after = Graph::load(&fixture, waiter_id).await;
        assert_eq!(after.waiter.state, "recovery_required", "{context}");
        match &before.run {
            Some(run) if run.state == "running" => {
                assert_eq!(after.run, before.run, "{context}");
            }
            _ => after
                .run
                .iter()
                .for_each(|run| assert_eq!(run.state, "recovery_required", "{context}")),
        }
        if kept[0] {
            assert_eq!(after.call, before.call, "{context}");
        } else if let Some(call) = &after.call {
            assert_eq!(call.state, "recovery_required", "{context}");
        }
        if kept[1] {
            assert!(before.step.is_some(), "{context}");
            assert_eq!(after.step, before.step, "{context}");
        }
    }
    let other = Graph::load(&fixture, other.waiter_id().0).await;
    assert_eq!(other.states()[1..], ALL_WAITING[1..]);
}

/// A claimed wait whose checkpoint is certainly gone closes. Where that cannot
/// be known, the claim lapses and the wait stays open.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_claimed_wait_without_its_checkpoint_closes_only_with_evidence() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let waiter_id = registered.waiter_id().0;
    // Checkpoints cannot be deleted, so the waiter names one that never was.
    execute(
        &fixture,
        &format!(
            "UPDATE graphql_orm_ai_subscription_waiters \
             SET source_checkpoint_id = {} WHERE id = {}",
            AiOrmBackend::placeholder(1),
            AiOrmBackend::placeholder(2)
        ),
        &[SqlValue::Uuid(Uuid::new_v4()), SqlValue::Uuid(waiter_id)],
    )
    .await;
    let processed = fixture
        .service
        .process_next("deleted-checkpoint-worker")
        .await;
    let after = Graph::load(&fixture, waiter_id).await;
    if cfg!(feature = "_mssql") {
        assert!(
            matches!(processed, Err(AiError::PersistenceFailed)),
            "{processed:?}"
        );
        let mut expected = ALL_WAITING;
        expected[0] = Some("claimed");
        assert_eq!(after.states(), expected);
    } else {
        processed.expect("a wait that can never finish should close");
        for state in after.states() {
            assert!(
                !matches!(
                    state,
                    Some("waiting" | "claimed" | "waiting_subscription") | None
                ),
                "{:?}",
                after.states()
            );
        }
        assert!(after.call.expect("call").completed_at.is_some());
    }
}

/// The SQL blocks of the 0.408.0 section of the migration guide, as published.
fn published_sql() -> Vec<String> {
    let guide = include_str!("../../../MIGRATION.md");
    let section = guide
        .split("\n## ")
        .find(|section| section.starts_with("0.407.0 to 0.408.0"))
        .expect("the guide should have this section");
    section
        .split("```sql\n")
        .skip(1)
        .map(|block| {
            block
                .split("```")
                .next()
                .expect("the block should end")
                .trim()
                .to_owned()
        })
        .collect()
}

/// How many rows a published query finds.
async fn found(fixture: &WaitFixture, query: &str) -> usize {
    AiOrmBackend::fetch_rows(fixture.database.pool(), query, &[])
        .await
        .unwrap_or_else(|error| panic!("{query}: {error}"))
        .len()
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_the_published_repair_closes_waits_that_were_left_open() {
    let blocks = published_sql();
    let [open_calls, open_runs, repair] = blocks.as_slice() else {
        panic!("the guide should have two queries and one repair: {blocks:?}");
    };
    let statements = repair
        .split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(statements.len(), 3);

    let fixture = wait_fixture().await;
    let mut waits = Vec::new();
    for _ in 0..5 {
        waits.push(fixture.register().await.waiter_id().0);
    }
    let [only_call, with_run, active, archived, healthy] = waits[..] else {
        unreachable!("five waits are registered");
    };
    // What earlier versions left behind.
    let closed_at = TEST_NOW - 10_000;
    for (index, waiter_id) in [only_call, with_run, active, archived]
        .into_iter()
        .enumerate()
    {
        let graph = Graph::load(&fixture, waiter_id).await;
        if waiter_id == only_call {
            AiRunRecord::update_by_id(
                &fixture.database,
                &graph.waiter.run_id,
                UpdateAiRunRecordInput {
                    state: Some("recovery_required".to_owned()),
                    error_code: Some(Some(REASON.to_owned())),
                    ..Default::default()
                },
            )
            .await
            .expect("run updates")
            .expect("run exists");
        }
        execute(
            &fixture,
            &format!(
                "UPDATE graphql_orm_ai_subscription_waiters \
                 SET state = 'recovery_required', updated_at = {} WHERE id = {}",
                AiOrmBackend::placeholder(1),
                AiOrmBackend::placeholder(2)
            ),
            &[
                SqlValue::Int(closed_at + index as i64),
                SqlValue::Uuid(waiter_id),
            ],
        )
        .await;
    }
    for (waiter_id, state) in [(with_run, "deleting"), (archived, "archived")] {
        let session_id = Graph::load(&fixture, waiter_id).await.waiter.session_id;
        AiSessionRecord::update_by_id(
            &fixture.database,
            &session_id,
            UpdateAiSessionRecordInput {
                state: Some(state.to_owned()),
                deleted_at: (state == "deleting").then_some(Some(TEST_NOW - 120)),
                ..Default::default()
            },
        )
        .await
        .expect("session updates")
        .expect("session exists");
    }
    // `claim_next` does not close them by itself, and an open run still blocks
    // a purge. (As of 0.412.0 retention itself closes leftover open calls/steps
    // of an already-closed run on a deleting session, so `only_call`'s session
    // is deleted after this pre-repair check to still exercise the 0.408.0
    // repair SQL on both cases.)
    while let Some(claim) = fixture
        .service
        .claim_next("repair-worker")
        .await
        .expect("claim should succeed")
    {
        assert_eq!(claim.waiter_id().0, healthy);
    }
    let left = Graph::load(&fixture, with_run).await;
    assert_eq!(left.states()[1..], ALL_WAITING[1..]);
    let only_call_session = Graph::load(&fixture, only_call).await.waiter.session_id;
    #[cfg(not(feature = "_mssql"))]
    let stuck_sessions = [only_call_session, left.waiter.session_id];
    #[cfg(not(feature = "_mssql"))]
    assert!(!delete_and_purge(&fixture, left.waiter.session_id, async |_| {}).await);
    AiSessionRecord::update_by_id(
        &fixture.database,
        &only_call_session,
        UpdateAiSessionRecordInput {
            state: Some("deleting".to_owned()),
            deleted_at: Some(Some(TEST_NOW - 120)),
            ..Default::default()
        },
    )
    .await
    .expect("session updates")
    .expect("session exists");

    assert_eq!(found(&fixture, open_calls).await, 1);
    assert_eq!(found(&fixture, open_runs).await, 3);
    let mut untouched = Vec::new();
    for waiter_id in [active, archived, healthy] {
        untouched.push(Graph::load(&fixture, waiter_id).await.versions());
    }
    for statement in &statements {
        execute(&fixture, statement, &[]).await;
    }
    let mut repaired = Vec::new();
    for (index, waiter_id) in [only_call, with_run].into_iter().enumerate() {
        let graph = Graph::load(&fixture, waiter_id).await;
        graph.assert_closed("repaired");
        let closed_at = Some(closed_at + index as i64);
        let call = graph.call.as_ref().expect("call exists");
        assert_eq!(call.completed_at, closed_at);
        assert_eq!(call.authorization_code.as_deref(), Some(REASON));
        let step = graph.step.as_ref().expect("step exists");
        assert_eq!(step.finished_at, closed_at);
        assert_eq!(step.error_code.as_deref(), Some(REASON));
        repaired.push(graph.versions());
    }
    assert_eq!(found(&fixture, open_calls).await, 0);
    assert_eq!(found(&fixture, open_runs).await, 2);

    // Running it again changes nothing, and it never touched the others.
    for statement in &statements {
        execute(&fixture, statement, &[]).await;
    }
    for (waiter_id, versions) in [only_call, with_run].into_iter().zip(repaired) {
        assert_eq!(Graph::load(&fixture, waiter_id).await.versions(), versions);
    }
    for (waiter_id, versions) in [active, archived, healthy].into_iter().zip(untouched) {
        assert_eq!(Graph::load(&fixture, waiter_id).await.versions(), versions);
    }

    // The owner cancels the runs of sessions that were not deleted.
    for waiter_id in [active, archived] {
        let run = Graph::load(&fixture, waiter_id).await.run.expect("run");
        cancel(&fixture, &run).await;
        let graph = Graph::load(&fixture, waiter_id).await;
        assert_eq!(graph.states()[1..], [Some("cancelled"); 3]);
    }
    assert_eq!(found(&fixture, open_runs).await, 0);

    #[cfg(not(feature = "_mssql"))]
    {
        // Every pass looks at all sessions.
        assert!(delete_and_purge(&fixture, stuck_sessions[0], async |_| {}).await);
        for session_id in stuck_sessions {
            let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
                .await
                .expect("session loads")
                .expect("session shell remains");
            assert_eq!(session.state, "deleted");
        }
    }
}

async fn cancel(fixture: &WaitFixture, run: &AiRunRecord) {
    let cancellation = crate::OrmAiRunCancellationService::new(
        fixture.database.clone(),
        Arc::new(TestAccess(fixture.access_allowed.clone())),
        Arc::new(TestProtection),
        Arc::new(crate::DatabaseManagedContentProtector),
        Arc::new(TestPrincipalResolver {
            principal: fixture.principal.clone(),
            active: fixture.principal_active.clone(),
            clock: fixture.clock.clone(),
        }),
        fixture.clock.clone(),
        crate::AiRunCancellationLimits::default(),
        Arc::new(crate::AiRunCancellationHub::new(8).expect("cancellation hub")),
    );
    crate::AiRunCancellationService::request_cancellation(
        &cancellation,
        &fixture.principal,
        crate::CancelAiRunInput {
            session_id: run.session_id,
            run_id: run.id,
            client_request_id: Uuid::new_v4(),
        },
    )
    .await
    .expect("the owner should cancel the run");
}

/// Finding 6 (#1531): a subscription wait whose stored `principal_reference`
/// cannot be decoded (on the run, the waiter, or both) closes cleanly when its
/// session is `deleting` (and purges on SQLite/PostgreSQL), while an active
/// session's wait stays open.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_subscription_wait_unreadable_principal_closes_only_when_deleting() {
    for damage in ["run", "waiter", "both"] {
        let fixture = wait_fixture().await;

        // Active session with unreadable principal_reference must stay open.
        let active_wait = fixture.register().await;
        let active_id = active_wait.waiter_id().0;
        let active_graph = Graph::load(&fixture, active_id).await;
        if damage == "run" || damage == "both" {
            AiRunRecord::update_by_id(
                &fixture.database,
                &active_graph.waiter.run_id,
                UpdateAiRunRecordInput {
                    principal_reference: Some(serde_json::json!({"corrupted": true})),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        if damage == "waiter" || damage == "both" {
            AiSubscriptionWaiterRecord::update_by_id(
                &fixture.database,
                &active_id,
                UpdateAiSubscriptionWaiterRecordInput {
                    principal_reference: Some(serde_json::json!({"corrupted": true})),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        let active_claimed = fixture
            .service
            .claim_next("unreadable-ref-active-worker")
            .await
            .expect("claim must handle active damaged wait without crashing");
        if let Some(claimed) = active_claimed {
            let err = fixture
                .service
                .process_next("unreadable-ref-active-worker")
                .await;
            let _ = (claimed, err);
        }
        let active_after = Graph::load(&fixture, active_id).await;
        assert_ne!(
            active_after.run.as_ref().unwrap().state,
            "cancelled",
            "{damage}: active session wait must not close"
        );
        assert_ne!(
            active_after.run.as_ref().unwrap().state,
            "recovery_required",
            "{damage}: active session wait must not close as recovery_required"
        );

        // Deleting session with unreadable principal_reference closes cleanly.
        let del_wait = fixture.register().await;
        let del_id = del_wait.waiter_id().0;
        let del_graph = Graph::load(&fixture, del_id).await;
        let del_session_id = del_graph.waiter.session_id;
        AiSessionRecord::update_by_id(
            &fixture.database,
            &del_session_id,
            UpdateAiSessionRecordInput {
                state: Some("deleting".to_owned()),
                deleted_at: Some(Some(TEST_NOW - 120)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        if damage == "run" || damage == "both" {
            AiRunRecord::update_by_id(
                &fixture.database,
                &del_graph.waiter.run_id,
                UpdateAiRunRecordInput {
                    principal_reference: Some(serde_json::json!({"corrupted": true})),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        if damage == "waiter" || damage == "both" {
            AiSubscriptionWaiterRecord::update_by_id(
                &fixture.database,
                &del_id,
                UpdateAiSubscriptionWaiterRecordInput {
                    principal_reference: Some(serde_json::json!({"corrupted": true})),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        // Drive claim + process until the deleting wait closes.
        for _ in 0..4 {
            let _ = fixture
                .service
                .process_next("unreadable-ref-deleting-worker")
                .await;
            let current = Graph::load(&fixture, del_id).await;
            if matches!(
                current.waiter.state.as_str(),
                "cancelled" | "recovery_required"
            ) {
                break;
            }
        }
        let del_after = Graph::load(&fixture, del_id).await;
        assert!(
            matches!(
                del_after.waiter.state.as_str(),
                "cancelled" | "recovery_required"
            ),
            "{damage}: deleting waiter must close, got {}",
            del_after.waiter.state
        );
        assert!(
            matches!(
                del_after.run.as_ref().unwrap().state.as_str(),
                "cancelled" | "recovery_required"
            ),
            "{damage}: deleting run must close, got {}",
            del_after.run.as_ref().unwrap().state
        );
        assert_eq!(
            del_after.call.as_ref().unwrap().state,
            "recovery_required",
            "{damage}: deleting call must close as recovery_required"
        );
        assert_eq!(
            del_after.step.as_ref().unwrap().state,
            "recovery_required",
            "{damage}: deleting step must close as recovery_required"
        );
        #[cfg(not(feature = "_mssql"))]
        assert!(
            delete_and_purge(&fixture, del_session_id, async |_| {}).await,
            "{damage}: deleting session with unreadable principal_reference must purge"
        );
    }

    // Direct `open_claim` path (Finding 7, fault 7): claim while active, then
    // mark the session deleting and corrupt `waiter.principal_reference` before
    // `process_claim` runs. `open_claim` must close the wait rather than failing
    // with `PersistenceFailed` on decoding the reference first.
    let fixture = wait_fixture().await;
    let claimed_wait = fixture.register().await;
    let claimed_id = claimed_wait.waiter_id().0;
    let claim = fixture
        .service
        .claim_next("open-claim-deleting-worker")
        .await
        .expect("claim while active should succeed")
        .expect("waiter should be claimed");
    assert_eq!(claim.waiter_id.0, claimed_id);
    let claimed_graph = Graph::load(&fixture, claimed_id).await;
    let claimed_session_id = claimed_graph.waiter.session_id;
    AiSessionRecord::update_by_id(
        &fixture.database,
        &claimed_session_id,
        UpdateAiSessionRecordInput {
            state: Some("deleting".to_owned()),
            deleted_at: Some(Some(TEST_NOW - 120)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiSubscriptionWaiterRecord::update_by_id(
        &fixture.database,
        &claimed_id,
        UpdateAiSubscriptionWaiterRecordInput {
            principal_reference: Some(serde_json::json!({"corrupted": true})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fixture
        .service
        .process_claim(claim)
        .await
        .expect("open_claim on deleting session with unreadable waiter principal_reference must close the wait");
    let after_open_claim = Graph::load(&fixture, claimed_id).await;
    assert_eq!(after_open_claim.waiter.state, "failed");
    assert_eq!(after_open_claim.call.as_ref().unwrap().state, "failed");
    assert_eq!(after_open_claim.run.as_ref().unwrap().state, "failed");
    #[cfg(not(feature = "_mssql"))]
    assert!(
        delete_and_purge(&fixture, claimed_session_id, async |_| {}).await,
        "deleting session closed via open_claim must purge"
    );

    // Direct `open_claim` tenant mismatch (r3 Finding 6): when a deleting
    // session's waiter has a readable `principal_reference` with matching
    // owner kind & subject but a different `tenant_id`, `open_claim` must
    // refuse with `PersistenceFailed` and leave the wait/run/call open.
    let fixture = wait_fixture().await;
    let mismatch_wait = fixture.register().await;
    let mismatch_id = mismatch_wait.waiter_id().0;
    let mismatch_claim = fixture
        .service
        .claim_next("open-claim-tenant-mismatch-worker")
        .await
        .expect("claim while active should succeed")
        .expect("waiter should be claimed");
    assert_eq!(mismatch_claim.waiter_id.0, mismatch_id);
    let mismatch_graph = Graph::load(&fixture, mismatch_id).await;
    let mismatch_session_id = mismatch_graph.waiter.session_id;
    let mut mismatch_ref: agql_auth::PrincipalReference =
        serde_json::from_value(mismatch_graph.waiter.principal_reference.clone())
            .expect("fixture waiter principal_reference should deserialize");
    mismatch_ref.tenant_id = Some("tenant-other".to_owned());
    AiSessionRecord::update_by_id(
        &fixture.database,
        &mismatch_session_id,
        UpdateAiSessionRecordInput {
            state: Some("deleting".to_owned()),
            deleted_at: Some(Some(TEST_NOW - 120)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiSubscriptionWaiterRecord::update_by_id(
        &fixture.database,
        &mismatch_id,
        UpdateAiSubscriptionWaiterRecordInput {
            principal_reference: Some(serde_json::to_value(&mismatch_ref).unwrap()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mismatch_err = fixture
        .service
        .process_claim(mismatch_claim)
        .await
        .expect_err(
            "open_claim must fail closed when deleting waiter tenant_id disagrees with session",
        );
    assert!(
        matches!(mismatch_err, AiError::PersistenceFailed),
        "expected PersistenceFailed on tenant mismatch, got {mismatch_err:?}"
    );
    let after_mismatch = Graph::load(&fixture, mismatch_id).await;
    assert_eq!(after_mismatch.waiter.state, "claimed");
    assert_eq!(
        after_mismatch.run.as_ref().unwrap().state,
        "waiting_subscription"
    );
    assert_eq!(
        after_mismatch.call.as_ref().unwrap().state,
        "waiting_subscription"
    );
}
