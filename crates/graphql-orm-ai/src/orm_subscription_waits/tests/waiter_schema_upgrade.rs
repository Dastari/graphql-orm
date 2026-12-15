//! Upgrade of a populated 0.92.0 store to 0.93.0, and the plans of the
//! subscription-wait claim statements on the upgraded store.
use super::super::claiming::{CandidateScan, candidate_scans};
use super::*;
use graphql_orm::graphql::orm::PageInput;
use graphql_orm::graphql::orm::{
    ColumnModel, MigrationRisk, MigrationStep, OrmBackend, OrmSchemaModule, ReadQueryObserver,
    SchemaModel, SchemaModuleDescriptor, TableModel, backup_descriptors_from_entities,
    stable_schema_module_fingerprint,
};
use graphql_orm::graphql::orm::{EntityQuery, OrderDirection};

use crate::query_plan;
use crate::seeded_rows::{execute, refresh_statistics, row_uuid, seed_rows};

const WAITERS: &str = "graphql_orm_ai_subscription_waiters";
const OVERDUE_INDEX: &str = "idx_graphql_orm_ai_subscription_waiters_overdue";
const USAGE: &str = "graphql_orm_ai_usage_entries";
/// Absent on SQL Server, where the scope columns cannot be index keys.
#[cfg(not(feature = "_mssql"))]
const USAGE_INDEX: &str = "idx_graphql_orm_ai_usage_entries_scope_created";
const SUBMISSIONS: &str = "graphql_orm_ai_provider_background_submissions";
/// The index every filterable column has, under its generated name.
const EXAMINE_AFTER_INDEX: &str = "idx_graphql_orm_ai_provider_background_submiss_0586a31d24b4c53c";
/// Filterable on SQL Server only, where the queue scans use it.
#[cfg(feature = "_mssql")]
const RECONCILED_AT_INDEX: &str = "idx_graphql_orm_ai_provider_background_submiss_f7daba86b0168cb8";
const SUBMISSION_CLAIM_INDEX: &str = "idx_graphql_orm_ai_provider_background_submissions_claim";
const SUBMISSION_EXPIRY_INDEX: &str = "idx_graphql_orm_ai_provider_background_submissions_expiry";
/// Every column 0.93.0 adds. All are 64-bit integers, zero for existing rows.
const NEW_COLUMNS: [(&str, &str); 3] = [
    (WAITERS, "claim_failure_kinds"),
    (SUBMISSIONS, "reconciliation_examine_after"),
    (SUBMISSIONS, "reconciliation_failure_kinds"),
];
/// The columns 0.94.0 and 0.95.0 add. They are null for existing rows.
const LATER_COLUMNS: [(&str, &str); 2] = [
    ("graphql_orm_ai_runs", "effect_free_generation"),
    ("graphql_orm_ai_runs", "assistant_output_generation"),
];
/// Every index 0.93.0 adds, as the migration guide lists them.
#[cfg(not(feature = "_mssql"))]
const NEW_INDEXES: &[(&str, &str, &str)] = &[
    (
        WAITERS,
        OVERDUE_INDEX,
        "state, claim_expires_at, expires_at, id",
    ),
    (
        USAGE,
        USAGE_INDEX,
        "scope_kind, scope_id, created_at DESC, id DESC",
    ),
    (
        SUBMISSIONS,
        EXAMINE_AFTER_INDEX,
        "reconciliation_examine_after",
    ),
    (
        SUBMISSIONS,
        SUBMISSION_CLAIM_INDEX,
        "state, reconciliation_examine_after, reconciliation_next_attempt_at, created_at, id, reconciliation_deadline",
    ),
    (
        SUBMISSIONS,
        SUBMISSION_EXPIRY_INDEX,
        "state, reconciliation_examine_after, reconciliation_deadline, created_at, id",
    ),
];
#[cfg(feature = "_mssql")]
const NEW_INDEXES: &[(&str, &str, &str)] = &[
    (
        WAITERS,
        OVERDUE_INDEX,
        "state, claim_expires_at, expires_at, id",
    ),
    (
        SUBMISSIONS,
        EXAMINE_AFTER_INDEX,
        "reconciliation_examine_after",
    ),
    (SUBMISSIONS, RECONCILED_AT_INDEX, "reconciled_at"),
    (
        SUBMISSIONS,
        SUBMISSION_CLAIM_INDEX,
        "reconciled_at, reconciliation_examine_after, reconciliation_next_attempt_at, created_at, id, reconciliation_deadline",
    ),
    (
        SUBMISSIONS,
        SUBMISSION_EXPIRY_INDEX,
        "reconciled_at, reconciliation_examine_after, reconciliation_deadline, created_at, id, reconciliation_next_attempt_at",
    ),
];
const ROWS: i64 = 5_000;
const WINDOW: usize = 50;
const CLAIM_INDEX: &str = "idx_graphql_orm_ai_subscription_waiters_claim";
/// Position of the scan for waiters that no claim has failed for.
const UNROTATED: usize = 0;
/// Position of the scan for timed-out waiters that no claim has failed for.
const UNROTATED_OVERDUE: usize = 2;

#[cfg(not(feature = "_mssql"))]
const RELEASED_0_92_0_FINGERPRINT: &str = "fe11ae70edc1fee5";
#[cfg(feature = "_mssql")]
const RELEASED_0_92_0_FINGERPRINT: &str = "16f66edba16b365b";

#[derive(Clone, Default)]
struct WaiterReads(Arc<Mutex<Vec<String>>>);

impl ReadQueryObserver for WaiterReads {
    fn on_read(&self, sql: &str, _fetched_rows: usize) {
        if sql.contains(WAITERS) {
            self.0.lock().expect("captured SQL").push(sql.to_owned());
        }
    }
}

/// The current schema without the additions since 0.92.0.
fn schema_0_92_0() -> SchemaModel {
    let module = crate::AiSchemaModule;
    let mut descriptors = backup_descriptors_from_entities(module.entities());
    for entity in &mut descriptors {
        let table = entity.table_name.trim_matches(['[', ']']).to_owned();
        entity.columns.retain(|column| {
            let column = (table.as_str(), column.column_name.as_str());
            !NEW_COLUMNS.contains(&column) && !LATER_COLUMNS.contains(&column)
        });
    }
    assert_eq!(
        stable_schema_module_fingerprint(
            &SchemaModuleDescriptor::new(
                crate::AI_SCHEMA_MODULE_ID,
                "0.92.0",
                crate::AI_TABLE_NAMESPACE
            ),
            &descriptors,
            module.restore_hooks(),
        ),
        RELEASED_0_92_0_FINGERPRINT,
        "removing the new columns must leave exactly the released 0.92.0 module"
    );
    let mut model = SchemaModel::from_entities(module.entities());
    for (table, new) in NEW_COLUMNS.into_iter().chain(LATER_COLUMNS) {
        table_mut(&mut model, table)
            .columns
            .retain(|column| column.name != new);
    }
    for (table, new, _) in NEW_INDEXES {
        let indexes = &mut table_mut(&mut model, table).indexes;
        let before = indexes.len();
        indexes.retain(|index| index.name != *new);
        assert_eq!(indexes.len() + 1, before, "{new}");
    }
    model
}

fn table_mut<'a>(model: &'a mut SchemaModel, name: &str) -> &'a mut TableModel {
    model
        .tables
        .iter_mut()
        .find(|table| table.table_name.trim_matches(['[', ']']) == name)
        .expect("module table")
}

/// Value of one column of seeded row `i`:
///
/// | rows      | state                                                        |
/// |-----------|--------------------------------------------------------------|
/// | 1-1400    | waiting                                                      |
/// | 1401-1450 | waiting, last claim failed                                   |
/// | 1451-4450 | overdue, last claim failed, with the earliest expiries       |
/// | 4451-4520 | overdue                                                      |
/// | 4521-4550 | claimed, lease live                                          |
/// | 4551-4560 | claimed, lease lapsed                                        |
/// | 4561-5000 | finished                                                     |
fn waiter_value(position: usize, column: &ColumnModel) -> Option<String> {
    let value = match column.name.as_str() {
        "id"
        | "run_id"
        | "session_id"
        | "tool_call_id"
        | "source_attempt_id"
        | "source_checkpoint_id"
        | "parked_checkpoint_id" => row_uuid(position),
        "waiter_fingerprint" if cfg!(feature = "sqlite") => "printf('waiter-%d', i)".to_owned(),
        "waiter_fingerprint" => "CONCAT('waiter-', i)".to_owned(),
        "state" => "CASE WHEN i <= 4520 THEN 'waiting' WHEN i <= 4560 THEN 'claimed' \
                    ELSE 'adopted' END"
            .to_owned(),
        "expires_at" => format!(
            "CASE WHEN i BETWEEN 1451 AND 4450 THEN {TEST_NOW} - 10000 - i \
             WHEN i BETWEEN 4451 AND 4520 THEN {TEST_NOW} - i ELSE {TEST_NOW} + i END"
        ),
        "claim_expires_at" => format!(
            "CASE WHEN i BETWEEN 1401 AND 4450 OR i BETWEEN 4551 AND 4560 THEN {TEST_NOW} - i \
             WHEN i BETWEEN 4521 AND 4550 THEN {TEST_NOW} + i END"
        ),
        "claim_generation" => "i".to_owned(),
        "created_at" | "updated_at" => format!("{TEST_NOW} - i"),
        _ => return None,
    };
    Some(value)
}

fn usage_value(position: usize, column: &ColumnModel) -> Option<String> {
    match column.name.as_str() {
        "id" | "budget_reservation_id" => Some(row_uuid(position)),
        "created_at" => Some(format!("{TEST_NOW} - i")),
        _ => None,
    }
}

/// Every fifth submission still waits for the provider; the others finished.
fn submission_value(position: usize, column: &ColumnModel) -> Option<String> {
    let text = |prefix: &str| {
        if cfg!(feature = "sqlite") {
            format!("printf('{prefix}-%d', i)")
        } else {
            format!("CONCAT('{prefix}-', i)")
        }
    };
    let value = match column.name.as_str() {
        "id"
        | "run_id"
        | "session_id"
        | "attempt_id"
        | "budget_reservation_id"
        | "egress_decision_id" => row_uuid(position),
        "submission_key" => text("submission"),
        "provider_response_id" => text("response"),
        "state" => "CASE WHEN i % 5 = 0 THEN 'waiting_provider' ELSE 'completed' END".to_owned(),
        "reconciliation_next_attempt_at" => {
            format!("CASE WHEN i % 5 = 0 THEN {TEST_NOW} + i END")
        }
        "reconciliation_deadline" => format!("{TEST_NOW} + 100000 + i"),
        "created_at" => format!("{TEST_NOW} - i"),
        _ => return None,
    };
    Some(value)
}

/// Creates one of [`NEW_INDEXES`] the way the migration guide documents it.
async fn create_index(
    database: &Database<AiOrmBackend>,
    (table, index, columns): (&str, &str, &str),
) {
    let concurrently = if cfg!(feature = "postgres") {
        "CONCURRENTLY "
    } else {
        ""
    };
    let condition = if cfg!(feature = "_mssql") && index == SUBMISSION_EXPIRY_INDEX {
        " WHERE reconciliation_next_attempt_at IS NOT NULL"
    } else {
        ""
    };
    execute(
        database,
        &format!("CREATE INDEX {concurrently}{index} ON {table} ({columns}){condition}"),
    )
    .await;
}

fn sorts(plan: &str) -> bool {
    ["TEMP B-TREE", "Sort"]
        .iter()
        .any(|operator| plan.contains(operator))
}

/// The plan of a production candidate scan, from the statement the ORM renders
/// for it.
async fn scan_plan(
    database: &Database<AiOrmBackend>,
    reads: &WaiterReads,
    scan: &CandidateScan,
) -> String {
    let state = scan
        .filter
        .state
        .as_ref()
        .and_then(|state| state.eq.as_deref())
        .expect("every scan fixes the state");
    // SQL Server can evict a plan before it is read: run the scan again then.
    for _ in 0..5 {
        reads.0.lock().expect("captured SQL").clear();
        EntityQuery::<AiSubscriptionWaiterRecord, AiOrmBackend>::new()
            .filter(&scan.filter)
            .order_by_fields(scan.order.iter().map(|field| (*field, OrderDirection::Asc)))
            .paginate(&PageInput {
                limit: Some(WINDOW as i64),
                ..Default::default()
            })
            .fetch_all(database)
            .await
            .expect("candidate scan should run");
        let sql = reads
            .0
            .lock()
            .expect("captured SQL")
            .pop()
            .expect("the scan should be observed");
        // Binds appear in the order the filter renders them.
        let mut values = vec![format!("'{state}'"), TEST_NOW.to_string()];
        if sql.find("expires_at <=") < sql.find("(state =") && sql.contains("expires_at <=") {
            values.reverse();
        }
        if let Some(plan) = query_plan::query_plan(database, &sql, &values).await {
            return plan;
        }
    }
    panic!("the server kept no plan for a candidate scan");
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_populated_0_92_0_store_upgrades_additively_and_seeks_timeouts() {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("SQLite opens");
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database()
        .await
        .expect("owned database is required for the waiter upgrade");
    let reads = WaiterReads::default();
    let database = database.with_read_query_observer(reads.clone());
    let module = crate::AiSchemaModule;

    let mut legacy = schema_0_92_0();
    let install = database
        .schema()
        .plan_migration(
            "ai-0-92-0",
            "AI 0.92.0",
            &SchemaModel::from_entities(&[]),
            &legacy,
        )
        .expect("0.92.0 should plan");
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&install, ApplyOptions::default())
        .await
        .expect("0.92.0 should apply");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &install).await;

    let waiter_columns = table_mut(&mut legacy, WAITERS).columns.clone();
    seed_rows(&database, WAITERS, &waiter_columns, ROWS, waiter_value).await;
    let usage_columns = table_mut(&mut legacy, USAGE).columns.clone();
    seed_rows(&database, USAGE, &usage_columns, ROWS, usage_value).await;
    let submission_columns = table_mut(&mut legacy, SUBMISSIONS).columns.clone();
    seed_rows(
        &database,
        SUBMISSIONS,
        &submission_columns,
        ROWS,
        submission_value,
    )
    .await;

    let upgrade = database
        .schema()
        .plan_migration_to_entities("ai-0-93-0", "AI 0.93.0", module.entities())
        .await
        .expect("0.93.0 should plan");
    assert!(
        upgrade
            .steps
            .iter()
            .all(|step| step.risk == MigrationRisk::Additive),
        "{:?}",
        upgrade.steps
    );
    let mut steps = upgrade
        .steps
        .iter()
        .map(|step| match &step.step {
            MigrationStep::AddColumn {
                table_name, column, ..
            } => {
                let added = (table_name.trim_matches(['[', ']']), column.name.as_str());
                let later = LATER_COLUMNS.contains(&added);
                assert_eq!(column.nullable, later, "{added:?}");
                assert_eq!(
                    column.default.as_deref(),
                    (!later).then_some("0"),
                    "{added:?}"
                );
                added
            }
            MigrationStep::CreateIndex {
                table_name, index, ..
            } if !index.is_unique => (table_name.trim_matches(['[', ']']), index.name),
            other => panic!("unexpected step: {other:?}"),
        })
        .collect::<Vec<_>>();
    steps.sort_unstable();
    let mut expected = NEW_COLUMNS
        .into_iter()
        .chain(LATER_COLUMNS)
        .chain(NEW_INDEXES.iter().map(|(table, index, _)| (*table, *index)))
        .collect::<Vec<_>>();
    expected.sort_unstable();
    assert_eq!(steps, expected);
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&upgrade, ApplyOptions::default())
        .await
        .expect("0.93.0 should apply to a populated store");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &upgrade).await;
    let replan = database
        .schema()
        .plan_migration_to_entities("ai-0-93-0-replan", "replan", module.entities())
        .await
        .expect("replan should succeed");
    assert!(replan.steps.is_empty(), "{:?}", replan.statements);

    // Every row keeps its values, and none claims an already audited failure.
    for (table, filter, expected) in [
        (WAITERS, "claim_failure_kinds = 0", ROWS),
        (
            WAITERS,
            "state = 'waiting' AND claim_expires_at IS NULL",
            1_470,
        ),
        (
            WAITERS,
            "state = 'waiting' AND claim_expires_at IS NOT NULL",
            3_050,
        ),
        (
            WAITERS,
            "state = 'claimed' AND claim_expires_at IS NOT NULL",
            40,
        ),
        (
            WAITERS,
            "state = 'adopted' AND claim_expires_at IS NULL",
            440,
        ),
        (USAGE, "input_tokens = 1 AND tenant_id IS NULL", ROWS),
        (
            SUBMISSIONS,
            "reconciliation_examine_after = 0 AND reconciliation_failure_kinds = 0",
            ROWS,
        ),
        (
            SUBMISSIONS,
            "state = 'waiting_provider' AND reconciliation_next_attempt_at IS NOT NULL",
            ROWS / 5,
        ),
    ] {
        let rows = AiOrmBackend::fetch_rows(
            database.pool(),
            &format!("SELECT id FROM {table} WHERE {filter}"),
            &[],
        )
        .await
        .expect("upgraded rows should read");
        assert_eq!(rows.len() as i64, expected, "{table}: {filter}");
    }

    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    let scope =
        AiScope::new("workspace", "subscription-workspace").with_tenant_id("tenant-subscription");
    let limits = AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        WINDOW,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("scan limits");
    let fixture = wait_fixture_on(
        database.clone(),
        test_principal(),
        scope.clone(),
        Arc::new(FixedClock::new(
            OffsetDateTime::from_unix_timestamp(TEST_NOW).expect("test time"),
        )),
        test_rules(scope),
        Arc::new(TestEgressAudit),
        limits,
        #[cfg(not(feature = "sqlite"))]
        server,
    )
    .await;

    // Waiters whose claims keep failing never crowd out a fresh timeout.
    let candidates = fixture
        .service
        .load_claim_candidates(OffsetDateTime::from_unix_timestamp(TEST_NOW).expect("test time"))
        .await
        .expect("candidates should load");
    assert_eq!(candidates.len(), WINDOW);
    assert!(
        candidates
            .iter()
            .all(|waiter| waiter.claim_expires_at.is_none() && waiter.expires_at <= TEST_NOW)
    );

    refresh_statistics(&database, WAITERS).await;
    let mut plans = Vec::new();
    for scan in &candidate_scans(TEST_NOW) {
        plans.push(scan_plan(&database, &reads, scan).await);
    }
    // Healthy waiters are read in order, and the timeout scan starts at the
    // first timeout that can be claimed instead of reading past every overdue
    // waiter that keeps failing.
    for (scan, index) in [(UNROTATED, CLAIM_INDEX), (UNROTATED_OVERDUE, OVERDUE_INDEX)] {
        assert!(plans[scan].contains(index), "{}", plans[scan]);
        assert!(!sorts(&plans[scan]), "{}", plans[scan]);
    }

    // Indexes built by hand are accepted as the module's own.
    for (table, index, columns) in NEW_INDEXES {
        let on_table = if cfg!(feature = "_mssql") {
            format!(" ON {table}")
        } else {
            String::new()
        };
        execute(&database, &format!("DROP INDEX {index}{on_table}")).await;
        create_index(&database, (table, index, columns)).await;
    }
    let replan = database
        .schema()
        .plan_migration_to_entities("ai-0-93-0-prebuilt", "prebuilt", module.entities())
        .await
        .expect("replan should succeed");
    assert!(replan.steps.is_empty(), "{:?}", replan.statements);
}

/// The optional preparation of the migration guide, done while 0.405.0 still
/// runs: the migration then only adds the remaining columns.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_schema_prepared_ahead_of_0_93_0_is_accepted() {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("SQLite opens");
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database()
        .await
        .expect("owned database is required for the prepared upgrade");
    let install = database
        .schema()
        .plan_migration(
            "ai-0-92-0",
            "AI 0.92.0",
            &SchemaModel::from_entities(&[]),
            &schema_0_92_0(),
        )
        .expect("0.92.0 should plan");
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&install, ApplyOptions::default())
        .await
        .expect("0.92.0 should apply");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &install).await;

    let (add, integer) = if cfg!(feature = "_mssql") {
        ("ADD", "BIGINT")
    } else if cfg!(feature = "postgres") {
        ("ADD COLUMN", "BIGINT")
    } else {
        ("ADD COLUMN", "INTEGER")
    };
    execute(
        &database,
        &format!(
            "ALTER TABLE {SUBMISSIONS} {add} reconciliation_examine_after {integer} NOT NULL DEFAULT 0"
        ),
    )
    .await;
    for index in NEW_INDEXES {
        create_index(&database, *index).await;
    }
    let upgrade = database
        .schema()
        .plan_migration_to_entities("ai-0-93-0", "AI 0.93.0", crate::AiSchemaModule.entities())
        .await
        .expect("0.93.0 should plan");
    let mut columns = upgrade
        .steps
        .iter()
        .map(|step| match &step.step {
            MigrationStep::AddColumn { column, .. } => column.name.as_str(),
            other => panic!("unexpected step: {other:?}"),
        })
        .collect::<Vec<_>>();
    columns.sort_unstable();
    assert_eq!(
        columns,
        [
            "assistant_output_generation",
            "claim_failure_kinds",
            "effect_free_generation",
            "reconciliation_failure_kinds"
        ]
    );
}
