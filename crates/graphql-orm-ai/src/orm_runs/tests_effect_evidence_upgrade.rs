//! Upgrades of a populated store that add evidence to the run row: 0.94.0
//! adds the evidence that a run started no consequential call, and 0.95.0 the
//! record that a run stored its answer. Existing rows gain no evidence.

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
/// The column 0.94.0 adds.
const EFFECT_EVIDENCE: &str = "effect_free_generation";
/// The column 0.95.0 adds.
const ANSWER_EVIDENCE: &str = "assistant_output_generation";
const ROWS: i64 = 100;

#[cfg(not(feature = "_mssql"))]
const RELEASED_0_93_0_FINGERPRINT: &str = "5332a84d1a8ef5e1";
#[cfg(feature = "_mssql")]
const RELEASED_0_93_0_FINGERPRINT: &str = "f28555e6ec4f6375";
#[cfg(not(feature = "_mssql"))]
const RELEASED_0_94_0_FINGERPRINT: &str = "7f1c753bb556817c";
#[cfg(feature = "_mssql")]
const RELEASED_0_94_0_FINGERPRINT: &str = "7c81d4937246ab8b";

/// The current schema without the run columns `missing`, checked against the
/// released module `version`.
fn released_schema(version: &'static str, fingerprint: &str, missing: &[&str]) -> SchemaModel {
    let module = AiSchemaModule;
    let mut descriptors = backup_descriptors_from_entities(module.entities());
    for entity in &mut descriptors {
        if entity.table_name.trim_matches(['[', ']']) == RUNS {
            entity
                .columns
                .retain(|column| !missing.contains(&column.column_name.as_str()));
        }
    }
    assert_eq!(
        stable_schema_module_fingerprint(
            &SchemaModuleDescriptor::new(
                crate::AI_SCHEMA_MODULE_ID,
                version,
                crate::AI_TABLE_NAMESPACE
            ),
            &descriptors,
            module.restore_hooks(),
        ),
        fingerprint,
        "removing the new columns must leave exactly the released {version} module"
    );
    let mut model = SchemaModel::from_entities(module.entities());
    model
        .tables
        .iter_mut()
        .find(|table| table.table_name.trim_matches(['[', ']']) == RUNS)
        .expect("runs table")
        .columns
        .retain(|column| !missing.contains(&column.name.as_str()));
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

/// Installs the released module `version`, fills it with finished runs, and
/// upgrades it to the current entities: the plan adds exactly the `missing`
/// run columns, nullable and without a default, and every existing run reads
/// NULL in each of them.
async fn assert_populated_upgrade(version: &'static str, fingerprint: &str, missing: &[&str]) {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database().await.unwrap();

    let mut released = released_schema(version, fingerprint, missing);
    let install = database
        .schema()
        .plan_migration(
            "ai-released",
            "AI released",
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
        .plan_migration_to_entities("ai-current", "AI current", AiSchemaModule.entities())
        .await
        .unwrap();
    let mut added = upgrade
        .steps
        .iter()
        .map(|step| {
            assert_eq!(step.risk, MigrationRisk::Additive, "{step:?}");
            let MigrationStep::AddColumn {
                table_name, column, ..
            } = &step.step
            else {
                panic!("unexpected step: {step:?}");
            };
            assert_eq!(table_name.trim_matches(['[', ']']), RUNS);
            assert!(column.nullable && column.default.is_none(), "{column:?}");
            column.name.as_str()
        })
        .collect::<Vec<_>>();
    added.sort_unstable();
    let mut expected = missing.to_vec();
    expected.sort_unstable();
    assert_eq!(added, expected);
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
        .plan_migration_to_entities("ai-current-replan", "replan", AiSchemaModule.entities())
        .await
        .unwrap();
    assert!(replan.steps.is_empty(), "{:?}", replan.statements);
    // A value would claim to know something about a run the earlier version
    // held: that it started no consequential call, or that it answered.
    for column in missing {
        let unknown = AiOrmBackend::fetch_rows(
            database.pool(),
            &format!("SELECT id FROM {RUNS} WHERE {column} IS NULL"),
            &[],
        )
        .await
        .unwrap();
        assert_eq!(unknown.len() as i64, ROWS, "{column}");
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_populated_0_93_0_store_gains_no_evidence_for_existing_runs() {
    assert_populated_upgrade(
        "0.93.0",
        RELEASED_0_93_0_FINGERPRINT,
        &[EFFECT_EVIDENCE, ANSWER_EVIDENCE],
    )
    .await;
}

/// Schema module 0.95.0 adds one nullable column, and existing runs keep the
/// earlier rule for their answers (#1606).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_populated_0_94_0_store_gains_no_answer_record_for_existing_runs() {
    assert_populated_upgrade("0.94.0", RELEASED_0_94_0_FINGERPRINT, &[ANSWER_EVIDENCE]).await;
}
