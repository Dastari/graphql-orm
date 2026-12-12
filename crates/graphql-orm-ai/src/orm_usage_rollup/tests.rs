//! Plans of the production usage reads with a time range, on SQLite and
//! PostgreSQL. SQL Server has no index that starts with the usage scope.
//!
//! Pages without a range are left out on purpose: the ORM orders them by a null
//! rank that no index provides, so the database sorts the whole scope and may
//! pick any index that finds it (#1517).

use std::sync::{Arc, Mutex};

#[cfg(feature = "sqlite")]
use crate::AiOrmBackend;
use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_trait::async_trait;
#[cfg(feature = "sqlite")]
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{ColumnModel, OrmSchemaModule, ReadQueryObserver, SchemaModel};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use super::{AiUsageRollupLimits, OrmAiUsageRollupService};
use crate::{
    AiScope, AiUsageAccessPolicy, AiUsageDetailFilter, AiUsageDetailFilterInput, AiUsageReadAccess,
    AiUsageRollupQuery, AiUsageRollupQueryInput, AiUsageRollupService, AiUsageSourceFilter,
    query_plan, seeded_rows,
};

const USAGE: &str = "graphql_orm_ai_usage_entries";
const SCOPE_INDEX: &str = "idx_graphql_orm_ai_usage_entries_scope_created";
const NOW: i64 = 1_790_000_000;
const ROWS: i64 = 100_000;
/// The last 2,000 rows, one per second.
const WINDOW_START: i64 = NOW - 2_000;
const PAGE: i64 = 20;

#[derive(Clone, Default)]
struct UsageReads(Arc<Mutex<Vec<String>>>);

impl ReadQueryObserver for UsageReads {
    fn on_read(&self, sql: &str, _fetched_rows: usize) {
        if sql.contains(USAGE) {
            self.0.lock().expect("captured SQL").push(sql.to_owned());
        }
    }
}

struct Access(AiUsageReadAccess);

#[async_trait]
impl AiUsageAccessPolicy for Access {
    async fn read_access(&self, _: &AuthPrincipal, _: &AiScope) -> AiUsageReadAccess {
        self.0
    }
}

/// Twenty scopes, interleaved in time. Scope 1 has no tenant for half of its
/// rows; scope 2 has one tenant.
fn usage_value(position: usize, column: &ColumnModel) -> Option<String> {
    let concat = |prefix: &str, number: &str| {
        if cfg!(feature = "sqlite") {
            format!("printf('{prefix}-%d', {number})")
        } else {
            format!("CONCAT('{prefix}-', {number})")
        }
    };
    let value = match column.name.as_str() {
        "id" | "budget_reservation_id" => seeded_rows::row_uuid(position),
        "scope_kind" => "'workspace'".to_owned(),
        "scope_id" => concat("scope", "i % 20"),
        "tenant_id" => format!(
            "CASE WHEN i % 40 = 1 THEN NULL ELSE {} END",
            concat("tenant", "i % 20")
        ),
        "principal_kind" => "'user'".to_owned(),
        "principal_subject" => "'reader'".to_owned(),
        "provider_kind" => "'openai'".to_owned(),
        "input_tokens" => "10".to_owned(),
        "created_at" => format!("{NOW} - i"),
        _ => return None,
    };
    Some(value)
}

/// The literal for each bind of `sql`, from the column and operator before it.
fn literals(sql: &str, scope: &AiScope, cursor: &(i64, Uuid)) -> Vec<String> {
    let mut literals = Vec::new();
    let mut rest = sql;
    while let Some(at) = rest.find(['?', '$']) {
        let words = rest[..at]
            .split([' ', '(', ')'])
            .filter(|word| !word.is_empty());
        let words = words.collect::<Vec<_>>();
        let [.., column, operator] = words.as_slice() else {
            panic!("bind without a comparison: {sql}");
        };
        literals.push(match (*column, *operator) {
            ("scope_kind", "=") => format!("'{}'", scope.kind),
            ("scope_id", "=") => format!("'{}'", scope.id),
            ("tenant_id", "=") => format!("'{}'", scope.tenant_id.as_deref().expect("tenant")),
            ("principal_kind", "=") => "'user'".to_owned(),
            ("principal_subject", "=") => "'reader'".to_owned(),
            ("created_at", ">=") => WINDOW_START.to_string(),
            // The range bound stands alone; the cursor is part of a null check.
            ("created_at", "<") if rest[..at].ends_with("(created_at < ") => NOW.to_string(),
            ("created_at", "<" | ">" | "=") => cursor.0.to_string(),
            ("id", "<" | ">") => format!("'{}'", cursor.1),
            other => panic!("unexpected bind {other:?}: {sql}"),
        });
        rest = &rest[at + 1..];
    }
    literals
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_ranged_usage_reads_seek_the_scope_index() {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("SQLite opens");
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database()
        .await
        .expect("owned database is required for the usage plans");
    let reads = UsageReads::default();
    let database = database.with_read_query_observer(reads.clone());
    let module = crate::AiSchemaModule;
    let install = database
        .schema()
        .plan_migration_to_entities("usage-plans", "usage plans", module.entities())
        .await
        .expect("schema should plan");
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&install, graphql_orm::graphql::orm::ApplyOptions::default())
        .await
        .expect("schema should apply");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &install).await;
    let model = SchemaModel::from_entities(module.entities());
    let columns = &model
        .tables
        .iter()
        .find(|table| table.table_name == USAGE)
        .expect("usage table")
        .columns;
    seeded_rows::seed_rows(&database, USAGE, columns, ROWS, usage_value).await;
    seeded_rows::refresh_statistics(&database, USAGE).await;

    let reader = AuthPrincipal::from(
        AuthUser::new("reader".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata::default()),
    );
    for (scope, expected) in [
        (AiScope::new("workspace", "scope-1"), 50),
        (
            AiScope::new("workspace", "scope-2").with_tenant_id("tenant-2"),
            100,
        ),
    ] {
        for access in [
            AiUsageReadAccess::WholeScope,
            AiUsageReadAccess::OwnPrincipal,
        ] {
            let service = OrmAiUsageRollupService::new(database.clone(), Arc::new(Access(access)))
                .with_limits(AiUsageRollupLimits::new(1_000, PAGE).expect("limits"));
            let page = |after| {
                service.usage_details(
                    &reader,
                    scope.clone(),
                    AiUsageDetailFilter::try_from(
                        AiUsageDetailFilterInput::new().with_created_range(WINDOW_START, NOW),
                    )
                    .expect("detail filter"),
                    KeysetConnectionInput {
                        first: Some(PAGE),
                        after,
                        ..Default::default()
                    }
                    .validate(50, 200)
                    .expect("page"),
                )
            };
            reads.0.lock().expect("captured SQL").clear();
            let first = page(None).await.expect("first page");
            let last = first.edges.last().expect("a full page");
            let cursor = (last.node.created_at, last.node.id);
            let second = page(Some(last.cursor.clone())).await.expect("second page");
            assert_eq!(first.edges.len() + second.edges.len(), 2 * PAGE as usize);
            let rollup = service
                .usage_rollup(
                    &reader,
                    scope.clone(),
                    AiUsageRollupQuery::try_from(
                        AiUsageRollupQueryInput::new(WINDOW_START, NOW)
                            .with_source(AiUsageSourceFilter::OrmOnly),
                    )
                    .expect("rollup query"),
                )
                .await
                .expect("rollup");
            assert_eq!(rollup.totals.record_count, expected);

            let captured = std::mem::take(&mut *reads.0.lock().expect("captured SQL"));
            assert!(
                captured.len() as i64 >= 2 + expected / PAGE,
                "{captured:#?}"
            );
            for sql in captured {
                let literals = literals(&sql, &scope, &cursor);
                let plan = query_plan::query_plan(&database, &sql, &literals)
                    .await
                    .expect("explained plan");
                assert!(plan.contains(SCOPE_INDEX), "{access:?}: {sql}\n{plan}");
            }
        }
    }
}
