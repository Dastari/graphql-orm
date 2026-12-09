use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::prelude::SqliteBackend;

use crate::AiSchemaModule;

pub(super) async fn database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-webhook-receipt-test-v1",
            "AI webhook receipt test",
            module.entities(),
        )
        .await
        .expect("webhook schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("webhook schema should apply");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    database
}
