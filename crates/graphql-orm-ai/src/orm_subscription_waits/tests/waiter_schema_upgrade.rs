//! Upgrade of a populated 0.92.0 store to 0.93.0, and the plans of the
//! claim-candidate statements on the upgraded store.
use std::sync::Mutex;

use super::super::claiming::{CandidateScan, candidate_scans};
use super::*;
use graphql_orm::graphql::orm::PageInput;
use graphql_orm::graphql::orm::{
    ColumnModel, MigrationRisk, MigrationStep, OrmBackend, OrmSchemaModule, ReadQueryObserver,
    SchemaModel, SchemaModuleDescriptor, WriteBackend, backup_descriptors_from_entities,
    stable_schema_module_fingerprint,
};
use graphql_orm::graphql::orm::{EntityQuery, OrderDirection};

#[path = "../../../tests/support/query_plan.rs"]
mod query_plan;

const WAITERS: &str = "graphql_orm_ai_subscription_waiters";
const OVERDUE_INDEX: &str = "idx_graphql_orm_ai_subscription_waiters_overdue";
const NEW_COLUMN: &str = "claim_failure_kinds";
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

/// The current schema without the two 0.93.0 additions.
fn schema_0_92_0() -> SchemaModel {
    let module = crate::AiSchemaModule;
    let mut descriptors = backup_descriptors_from_entities(module.entities());
    for entity in &mut descriptors {
        if entity.table_name.trim_matches(['[', ']']) == WAITERS {
            entity
                .columns
                .retain(|column| column.column_name != NEW_COLUMN);
        }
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
        "removing the new column must leave exactly the released 0.92.0 module"
    );
    let mut model = SchemaModel::from_entities(module.entities());
    let waiters = waiter_table(&mut model);
    waiters.columns.retain(|column| column.name != NEW_COLUMN);
    waiters.indexes.retain(|index| index.name != OVERDUE_INDEX);
    model
}

fn waiter_table(model: &mut SchemaModel) -> &mut graphql_orm::graphql::orm::TableModel {
    model
        .tables
        .iter_mut()
        .find(|table| table.table_name.trim_matches(['[', ']']) == WAITERS)
        .expect("waiter table")
}

fn row_uuid(column: usize) -> String {
    if cfg!(feature = "sqlite") {
        format!("printf('%08x-0000-4000-8000-%012x', i, {column})")
    } else if cfg!(feature = "postgres") {
        "gen_random_uuid()".to_owned()
    } else {
        "NEWID()".to_owned()
    }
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
fn row_value(position: usize, column: &ColumnModel) -> String {
    match column.name.as_str() {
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
        _ if column.nullable => "NULL".to_owned(),
        _ if column.sql_type.to_ascii_uppercase().contains("INT") => "1".to_owned(),
        _ => "'{}'".to_owned(),
    }
}

async fn execute(database: &Database<AiOrmBackend>, sql: &str) {
    AiOrmBackend::execute_with_binds(database.pool(), sql, &[])
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn refresh_statistics(database: &Database<AiOrmBackend>) {
    execute(
        database,
        &if cfg!(feature = "_mssql") {
            format!("UPDATE STATISTICS {WAITERS} WITH FULLSCAN")
        } else {
            format!("ANALYZE {WAITERS}")
        },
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
    let state = scan
        .filter
        .state
        .as_ref()
        .and_then(|state| state.eq.as_deref())
        .expect("every scan fixes the state");
    // Binds appear in the order the filter renders them.
    let mut values = vec![format!("'{state}'"), TEST_NOW.to_string()];
    if sql.find("expires_at <=") < sql.find("(state =") && sql.contains("expires_at <=") {
        values.reverse();
    }
    let plan = query_plan::query_plan(database, &sql, &values).await;
    println!("{}\n{plan}\n", &sql[sql.find(" WHERE ").expect("filter")..]);
    plan
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_populated_0_92_0_waiters_upgrade_additively_and_seek_timeouts() {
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

    let columns = waiter_table(&mut legacy).columns.clone();
    let names = columns
        .iter()
        .map(|column| column.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let values = columns
        .iter()
        .enumerate()
        .map(|(position, column)| row_value(position, column))
        .collect::<Vec<_>>()
        .join(", ");
    // One digit table per decimal place: portable, and bounded by construction.
    let digits = "(SELECT 0 AS d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
                  UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
                  UNION ALL SELECT 8 UNION ALL SELECT 9)";
    execute(
        &database,
        &format!(
            "INSERT INTO {WAITERS} ({names}) SELECT {values} FROM \
             (SELECT a.d + 10 * b.d + 100 * c.d + 1000 * e.d + 1 AS i FROM {digits} a \
              CROSS JOIN {digits} b CROSS JOIN {digits} c CROSS JOIN {digits} e) n WHERE i <= {ROWS}"
        ),
    )
    .await;

    let upgrade = database
        .schema()
        .plan_migration_to_entities("ai-0-93-0", "AI 0.93.0", module.entities())
        .await
        .expect("0.93.0 should plan");
    println!("== upgrade\n{:#?}\n", upgrade.statements);
    assert_eq!(upgrade.steps.len(), 2, "{:?}", upgrade.steps);
    assert!(
        upgrade
            .steps
            .iter()
            .all(|step| step.risk == MigrationRisk::Additive),
        "{:?}",
        upgrade.steps
    );
    assert!(upgrade.steps.iter().any(|step| matches!(
        &step.step,
        MigrationStep::AddColumn { column, .. }
            if column.name == NEW_COLUMN && column.default.is_some()
    )));
    assert!(upgrade.steps.iter().any(|step| matches!(
        &step.step,
        MigrationStep::CreateIndex { index, .. }
            if index.name == OVERDUE_INDEX
                && index.columns == ["state", "claim_expires_at", "expires_at", "id"]
                && !index.is_unique
    )));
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
    for (filter, expected) in [
        ("claim_failure_kinds = 0", ROWS),
        ("state = 'waiting' AND claim_expires_at IS NULL", 1_470),
        ("state = 'waiting' AND claim_expires_at IS NOT NULL", 3_050),
        ("state = 'claimed' AND claim_expires_at IS NOT NULL", 40),
        ("state = 'adopted' AND claim_expires_at IS NULL", 440),
    ] {
        let rows = AiOrmBackend::fetch_rows(
            database.pool(),
            &format!("SELECT id FROM {WAITERS} WHERE {filter}"),
            &[],
        )
        .await
        .expect("upgraded rows should read");
        assert_eq!(rows.len() as i64, expected, "{filter}");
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

    refresh_statistics(&database).await;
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

    // An index built by hand before the upgrade, as the migration guide
    // allows for large tables, is accepted as the module's own.
    let on_waiters = if cfg!(feature = "_mssql") {
        format!(" ON {WAITERS}")
    } else {
        String::new()
    };
    execute(
        &database,
        &format!("DROP INDEX {OVERDUE_INDEX}{on_waiters}"),
    )
    .await;
    let concurrently = if cfg!(feature = "postgres") {
        "CONCURRENTLY "
    } else {
        ""
    };
    execute(
        &database,
        &format!(
            "CREATE INDEX {concurrently}{OVERDUE_INDEX} ON {WAITERS} \
             (state, claim_expires_at, expires_at, id)"
        ),
    )
    .await;
    let replan = database
        .schema()
        .plan_migration_to_entities("ai-0-93-0-prebuilt", "prebuilt", module.entities())
        .await
        .expect("replan should succeed");
    assert!(replan.steps.is_empty(), "{:?}", replan.statements);
}
