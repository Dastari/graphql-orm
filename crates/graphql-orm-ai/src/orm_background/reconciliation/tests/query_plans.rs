//! Plans of the queue scans on a large backlog of submissions.
//!
//! With only a few due submissions, PostgreSQL may read all of them and sort,
//! which costs no more. What matters is that a backlog is not read in full.

use std::sync::Mutex;

use graphql_orm::graphql::orm::{
    ColumnModel, EntityQuery, PageInput, ReadQueryObserver, SchemaModel,
};

use super::super::queue::{QueuePass, QueueScan, queue_scans};
use super::*;
use crate::{query_plan, seeded_rows};

const CLAIM_INDEX: &str = "idx_graphql_orm_ai_provider_background_submissions_claim";
const EXPIRY_INDEX: &str = "idx_graphql_orm_ai_provider_background_submissions_expiry";
const ROWS: i64 = 50_000;
const WINDOW: usize = 20;

#[derive(Clone, Default)]
struct SubmissionReads(Arc<Mutex<Vec<(String, usize)>>>);

impl ReadQueryObserver for SubmissionReads {
    fn on_read(&self, sql: &str, fetched_rows: usize) {
        if sql.contains(SUBMISSIONS) {
            self.0
                .lock()
                .expect("captured SQL")
                .push((sql.to_owned(), fetched_rows));
        }
    }
}

/// Value of one column of seeded row `i`. In both live states alike:
///
/// | rows          | submission                                      |
/// |---------------|-------------------------------------------------|
/// | 1-6000        | due, before its deadline                        |
/// | 6001-12000    | past its deadline                               |
/// | 12001-16000   | postponed, due for a check, before its deadline |
/// | 16001-20000   | postponed, due for a check, past its deadline   |
/// | 20001-22000   | not due                                         |
/// | 22001-50000   | finished, with its old deadline                 |
///
/// Every fourth finished one was cancelled before 0.407.0: it still has a
/// next-attempt time, and is due before every open submission. Half of the
/// finished ones were closed without a reconciliation.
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
        | "egress_decision_id" => seeded_rows::row_uuid(position),
        // As long as the real values, so that a table scan costs what it would.
        "request_hash" | "egress_manifest_hash" => format!("'{}'", "a".repeat(64)),
        "submission_key" => text(&"b".repeat(60)),
        "provider_response_id" => text("response"),
        "state" => "CASE WHEN i > 22000 AND i % 4 = 0 THEN 'cancelled' \
                    WHEN i > 22000 AND i % 2 = 1 THEN 'recovery_required' \
                    WHEN i > 22000 THEN 'completed' \
                    WHEN i % 2 = 0 THEN 'waiting_provider' ELSE 'reconciling' END"
            .to_owned(),
        "reconciled_at" => format!("CASE WHEN i > 22000 AND i % 2 = 0 THEN {NOW} - i END"),
        "reconciliation_next_attempt_at" => format!(
            "CASE WHEN i > 22000 AND i % 4 <> 0 THEN NULL \
             WHEN i BETWEEN 20001 AND 22000 THEN {NOW} + i ELSE {NOW} - i END"
        ),
        "reconciliation_deadline" => format!(
            "CASE WHEN i > 22000 OR i BETWEEN 6001 AND 12000 OR i BETWEEN 16001 AND 20000 \
             THEN {NOW} - i ELSE {NOW} + 100000 + i END"
        ),
        "reconciliation_examine_after" => {
            format!("CASE WHEN i BETWEEN 12001 AND 20000 THEN {NOW} - i ELSE 0 END")
        }
        "reconciliation_failure_kinds" => "0".to_owned(),
        "created_at" => format!("{NOW} - 100000 - i"),
        _ => return None,
    };
    Some(value)
}

/// The literal for each bind of `sql`, from the column and operator before it.
fn literals(sql: &str, state: Option<&str>) -> Vec<String> {
    let mut literals = Vec::new();
    let mut rest = sql;
    while let Some(at) = rest.find(['?', '$', '@']) {
        let words = rest[..at]
            .split([' ', '(', ')', ',', '[', ']'])
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>();
        let [.., column, operator] = words.as_slice() else {
            panic!("bind without a comparison: {sql}");
        };
        literals.push(match (*column, *operator) {
            ("state", "=") => format!("'{}'", state.expect("the scan fixes one state")),
            ("reconciliation_examine_after", "=" | ">")
            | ("reconciliation_next_attempt_at", ">") => "0".to_owned(),
            ("reconciliation_examine_after" | "reconciliation_next_attempt_at", "<=")
            | ("reconciliation_deadline", "<=" | ">") => NOW.to_string(),
            other => panic!("unexpected bind {other:?}: {sql}"),
        });
        rest = &rest[at + 1..];
    }
    literals
}

/// The statement and plan of one production scan. A transaction does not report
/// its reads, so this renders the scan outside one.
async fn scan_plan(
    database: &Database<AiOrmBackend>,
    reads: &SubmissionReads,
    scan: &QueueScan,
) -> (String, String) {
    let state = scan.filter.state.as_ref().and_then(|s| s.eq.as_deref());
    // SQL Server can evict a plan before it is read: run the scan again then.
    for _ in 0..5 {
        reads.0.lock().expect("captured SQL").clear();
        EntityQuery::<AiProviderBackgroundSubmissionRecord, AiOrmBackend>::new()
            .filter(&scan.filter)
            .order_by_fields(scan.order.iter().map(|field| (*field, OrderDirection::Asc)))
            .paginate(&PageInput {
                limit: Some(WINDOW as i64),
                ..Default::default()
            })
            .fetch_all(database)
            .await
            .expect("the scan should run");
        let (sql, fetched) = reads
            .0
            .lock()
            .expect("captured SQL")
            .pop()
            .expect("the scan should be observed");
        assert_eq!(fetched, WINDOW, "{sql}");
        if let Some(plan) = query_plan::query_plan(database, &sql, &literals(&sql, state)).await {
            return (sql, plan);
        }
    }
    panic!("the server kept no plan for a queue scan");
}

/// PostgreSQL may take either queue index for a postponed scan and sort the few
/// rows that share one time, so this checks the rows its nodes really returned.
fn assert_reads_one_window(plan: &str) {
    assert!(
        [CLAIM_INDEX, EXPIRY_INDEX]
            .iter()
            .any(|index| plan.contains(&format!("Index Scan using {index}"))),
        "{plan}"
    );
    let rows = plan
        .split("actual rows=")
        .skip(1)
        .map(|rest| {
            rest.split([' ', '.', ')'])
                .next()
                .and_then(|rows| rows.parse::<usize>().ok())
                .expect("row count")
        })
        .collect::<Vec<_>>();
    assert!(!rows.is_empty(), "{plan}");
    assert!(rows.iter().all(|rows| *rows <= 2 * WINDOW), "{plan}");
}

/// The servers SQL Server plans each scan for: CPUs and memory in megabytes.
/// Its costs depend on both, so a plan that only the machine running this test
/// gets proves little.
#[cfg(feature = "_mssql")]
const PLANNED_SERVERS: [(u32, u32); 6] = [
    (1, 2_048),
    (2, 2_048),
    (4, 3_072),
    (8, 16_384),
    (16, 65_536),
    (64, 262_144),
];
/// Pages one scan may read. The index and the rows of one window take about 100;
/// the table has several thousand.
#[cfg(feature = "_mssql")]
const MAXIMUM_PAGES: i64 = 250;
/// The optimizer's highest estimate for one scan. Reading the table costs about
/// 3.6, so a plan below this does not win by a narrow margin.
#[cfg(feature = "_mssql")]
const MAXIMUM_COST: f64 = 0.1;

/// Runs `sql` as the pool does, but planned for each of [`PLANNED_SERVERS`], and
/// asserts an ordered seek that reads little more than its window.
#[cfg(feature = "_mssql")]
async fn assert_seeks_on_every_server(queue: &Queue, sql: &str, index: &str) {
    use graphql_orm::graphql::orm::SqlValue;

    let values = literals(sql, None);
    let parameters = (1..=values.len())
        .map(|position| format!("@P{position} BIGINT"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut parallelism = Vec::new();
    for (cpus, memory) in PLANNED_SERVERS {
        // `OPTIMIZER_WHATIF` holds for this connection only. It is not
        // documented, so the plans have to confirm it below.
        queue
            .execute(&format!(
                "DBCC FREEPROCCACHE WITH NO_INFOMSGS;
                 DBCC OPTIMIZER_WHATIF('CPUs', {cpus}) WITH NO_INFOMSGS;
                 DBCC OPTIMIZER_WHATIF('MemoryMBs', {memory}) WITH NO_INFOMSGS;
                 EXEC sp_executesql N'{sql}', N'{parameters}', {};
                 DBCC OPTIMIZER_WHATIF('ResetAll') WITH NO_INFOMSGS;",
                values.join(", ")
            ))
            .await;
        let plan = query_plan::query_plan(&queue.database, sql, &values)
            .await
            .expect("the plan should still be cached");
        let number = |attribute: &str| {
            plan.split(&format!("{attribute}=\""))
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .and_then(|value| value.parse::<f64>().ok())
                .unwrap_or_else(|| panic!("the plan should have {attribute}\n{plan}"))
        };
        parallelism.push(number("EstimatedAvailableDegreeOfParallelism"));
        assert_ordered_seek(sql, &plan, index);
        let cost = number("StatementSubTreeCost");
        assert!(cost < MAXIMUM_COST, "cost {cost}\n{sql}\n{plan}");
        let pages = queue
            .database
            .pool()
            .fetch_rows(
                "SELECT MAX(q.last_logical_reads) FROM sys.dm_exec_query_stats AS q
                 CROSS APPLY sys.dm_exec_sql_text(q.sql_handle) AS s
                 WHERE CHARINDEX(@P1, s.text) > 0 AND s.text NOT LIKE N'%dm_exec_query_stats%'",
                &[SqlValue::String(sql.to_owned())],
            )
            .await
            .expect("query statistics should read")
            .first()
            .expect("query statistics")
            .try_get::<i64, _>(0)
            .expect("logical reads");
        assert!(pages <= MAXIMUM_PAGES, "{pages} pages\n{sql}\n{plan}");
    }
    // How SQL Server derives the parallelism is its own matter. But it has to
    // follow the number of CPUs, or every plan was made for this machine.
    let [one, two, .., most] = parallelism[..] else {
        panic!("several servers should be planned for");
    };
    assert!(
        one < two && two < most && parallelism.is_sorted(),
        "the planned CPUs had no effect: {parallelism:?}"
    );
}

/// No sort, no scan of a table or an index, and the rows from `index`.
fn assert_ordered_seek(sql: &str, plan: &str, index: &str) {
    assert!(plan.contains(index), "{sql}\n{plan}");
    assert!(
        !["TEMP B-TREE", "PhysicalOp=\"Sort\"", "Scan\""]
            .iter()
            .any(|operator| plan.contains(operator)),
        "{sql}\n{plan}"
    );
    if cfg!(feature = "_mssql") {
        assert!(plan.contains("PhysicalOp=\"Index Seek\""), "{sql}\n{plan}");
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_queue_scans_read_their_window_in_index_order() {
    let mut queue = Queue::new().await;
    let reads = SubmissionReads::default();
    queue.database = queue.database.with_read_query_observer(reads.clone());
    let module = crate::AiSchemaModule;
    let model = SchemaModel::from_entities(module.entities());
    let columns = &model
        .tables
        .iter()
        .find(|table| table.table_name.trim_matches(['[', ']']) == SUBMISSIONS)
        .expect("submission table")
        .columns;
    seeded_rows::seed_rows(
        &queue.database,
        SUBMISSIONS,
        columns,
        ROWS,
        submission_value,
    )
    .await;
    seeded_rows::refresh_statistics(&queue.database, SUBMISSIONS).await;

    // Considers a parallel plan for every statement, however cheap it is, with
    // as many CPUs as the server has.
    #[cfg(feature = "_mssql")]
    queue
        .execute(
            "EXEC sp_configure 'show advanced options', 1; RECONFIGURE;
             EXEC sp_configure 'max degree of parallelism', 0; RECONFIGURE;
             EXEC sp_configure 'cost threshold for parallelism', 0; RECONFIGURE;",
        )
        .await;

    let service = queue.service(WINDOW);
    for (pass, index, seeks) in [
        (
            QueuePass::Claim,
            CLAIM_INDEX,
            [
                "(state=? AND reconciliation_examine_after=? AND reconciliation_next_attempt_at<?)",
                "(state=? AND reconciliation_examine_after>? AND reconciliation_examine_after<?)",
            ],
        ),
        (
            QueuePass::Expiry,
            EXPIRY_INDEX,
            [
                "(state=? AND reconciliation_examine_after=? AND reconciliation_deadline<?)",
                "(state=? AND reconciliation_examine_after>? AND reconciliation_examine_after<?)",
            ],
        ),
    ] {
        let candidates = service
            .load_queue(pass, NOW)
            .await
            .expect("the queue should load");
        assert_eq!(candidates.len(), 2 * WINDOW);
        for candidate in candidates {
            let submission = queue.submission(candidate.submission_id).await;
            assert!(
                ["waiting_provider", "reconciling"].contains(&submission.state.as_str()),
                "{pass:?} loaded a {} submission",
                submission.state
            );
        }
        for (class, seek) in queue_scans(pass, NOW).iter().zip(seeks) {
            for scan in class {
                let (sql, plan) = scan_plan(&queue.database, &reads, scan).await;
                if cfg!(feature = "postgres") {
                    assert_reads_one_window(&plan);
                    continue;
                }
                assert_ordered_seek(&sql, &plan, index);
                if cfg!(feature = "sqlite") {
                    assert!(plan.contains(seek), "{sql}\n{plan}");
                }
                #[cfg(feature = "_mssql")]
                assert_seeks_on_every_server(&queue, &sql, index).await;
            }
        }
    }
}
