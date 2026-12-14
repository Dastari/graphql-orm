//! Upgrade of a populated 0.93.0 store to 0.94.0, which adds the evidence that
//! a run started no consequential call.

#[cfg(feature = "sqlite")]
use graphql_orm::db::Database;
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::ApplyOptions;
use graphql_orm::graphql::orm::{
    ColumnModel, MigrationRisk, MigrationStep, OrmBackend as _, OrmSchemaModule as _, SchemaModel,
    SchemaModuleDescriptor, backup_descriptors_from_entities, stable_schema_module_fingerprint,
};

use crate::seeded_rows::{row_uuid, seed_rows};
use crate::{AiOrmBackend, AiSchemaModule};

const RUNS: &str = "graphql_orm_ai_runs";
const EVIDENCE: &str = "effect_free_generation";
const ROWS: i64 = 100;

#[cfg(not(feature = "_mssql"))]
const RELEASED_0_93_0_FINGERPRINT: &str = "5332a84d1a8ef5e1";
#[cfg(feature = "_mssql")]
const RELEASED_0_93_0_FINGERPRINT: &str = "f28555e6ec4f6375";

/// The current schema without the new column.
fn schema_0_93_0() -> SchemaModel {
    let module = AiSchemaModule;
    let mut descriptors = backup_descriptors_from_entities(module.entities());
    for entity in &mut descriptors {
        if entity.table_name.trim_matches(['[', ']']) == RUNS {
            entity
                .columns
                .retain(|column| column.column_name != EVIDENCE);
        }
    }
    assert_eq!(
        stable_schema_module_fingerprint(
            &SchemaModuleDescriptor::new(
                crate::AI_SCHEMA_MODULE_ID,
                "0.93.0",
                crate::AI_TABLE_NAMESPACE
            ),
            &descriptors,
            module.restore_hooks(),
        ),
        RELEASED_0_93_0_FINGERPRINT,
        "removing the new column must leave exactly the released 0.93.0 module"
    );
    let mut model = SchemaModel::from_entities(module.entities());
    model
        .tables
        .iter_mut()
        .find(|table| table.table_name.trim_matches(['[', ']']) == RUNS)
        .expect("runs table")
        .columns
        .retain(|column| column.name != EVIDENCE);
    model
}

/// Finished runs that had one to five attempts.
fn run_value(position: usize, column: &ColumnModel) -> Option<String> {
    match column.name.as_str() {
        "id" | "session_id" | "input_message_id" => Some(row_uuid(position)),
        "state" => Some("'failed'".to_owned()),
        "lease_generation" => Some("1 + i % 5".to_owned()),
        _ => None,
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_populated_0_93_0_store_gains_no_evidence_for_existing_runs() {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database().await.unwrap();

    let mut released = schema_0_93_0();
    let install = database
        .schema()
        .plan_migration(
            "ai-0-93-0",
            "AI 0.93.0",
            &SchemaModel::from_entities(&[]),
            &released,
        )
        .unwrap();
    let columns = released
        .tables
        .iter_mut()
        .find(|table| table.table_name.trim_matches(['[', ']']) == RUNS)
        .unwrap()
        .columns
        .clone();
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&install, ApplyOptions::default())
        .await
        .unwrap();
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &install).await;
    seed_rows(&database, RUNS, &columns, ROWS, run_value).await;

    let upgrade = database
        .schema()
        .plan_migration_to_entities("ai-0-94-0", "AI 0.94.0", AiSchemaModule.entities())
        .await
        .unwrap();
    assert_eq!(upgrade.steps.len(), 1, "{:?}", upgrade.steps);
    assert_eq!(upgrade.steps[0].risk, MigrationRisk::Additive);
    let MigrationStep::AddColumn {
        table_name, column, ..
    } = &upgrade.steps[0].step
    else {
        panic!("unexpected step: {:?}", upgrade.steps[0]);
    };
    assert_eq!(table_name.trim_matches(['[', ']']), RUNS);
    assert_eq!(column.name, EVIDENCE);
    assert!(column.nullable && column.default.is_none());
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&upgrade, ApplyOptions::default())
        .await
        .unwrap();
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &upgrade).await;

    let replan = database
        .schema()
        .plan_migration_to_entities("ai-0-94-0-replan", "replan", AiSchemaModule.entities())
        .await
        .unwrap();
    assert!(replan.steps.is_empty(), "{:?}", replan.statements);
    // A value of zero or the current generation would claim to know something.
    let unknown = AiOrmBackend::fetch_rows(
        database.pool(),
        &format!("SELECT id FROM {RUNS} WHERE {EVIDENCE} IS NULL"),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(unknown.len() as i64, ROWS);
}
