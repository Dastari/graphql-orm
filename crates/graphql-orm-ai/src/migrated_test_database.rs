//! An empty AI schema on the selected backend, for service tests.

use graphql_orm::graphql::orm::OrmSchemaModule as _;
use graphql_orm::prelude::Database;

use crate::AiOrmBackend;

/// Keeps the disposable database server of a test alive. SQLite has none.
pub(crate) struct TestServer {
    #[cfg(not(feature = "sqlite"))]
    _server: crate::durable_database::OwnedServer,
}

#[cfg(feature = "postgres")]
impl TestServer {
    pub(crate) fn postgres(&self) -> &crate::durable_database::OwnedServer {
        &self._server
    }
}

pub(crate) async fn migrated_test_database() -> (Database<AiOrmBackend>, TestServer) {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database()
        .await
        .expect("an owned disposable database is required");
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-service-test-v1",
            "AI service test",
            crate::AiSchemaModule.entities(),
        )
        .await
        .expect("AI schema should plan");
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&plan, graphql_orm::graphql::orm::ApplyOptions::default())
        .await
        .expect("AI schema should apply");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &plan).await;
    (
        database,
        TestServer {
            #[cfg(not(feature = "sqlite"))]
            _server: server,
        },
    )
}
