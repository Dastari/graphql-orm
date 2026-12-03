//! Preserve the standalone create hook IDs when the key overrides formatting.
#![cfg(feature = "sqlite")]

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use sqlx::sqlite::{SqliteTypeInfo, SqliteValueRef};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
struct Key(i32);

impl Key {
    #[allow(clippy::inherent_to_string_shadow_display)]
    fn to_string(self) -> String {
        format!("hook-{}", self.0)
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, out)
    }
}

impl sqlx::Type<sqlx::Sqlite> for Key {
    fn type_info() -> SqliteTypeInfo {
        <String as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
}

impl sqlx::Decode<'_, sqlx::Sqlite> for Key {
    fn decode(value: SqliteValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        let value = <String as sqlx::Decode<'_, sqlx::Sqlite>>::decode(value)?;
        Ok(Self(value.parse()?))
    }
}

#[async_graphql::Scalar]
impl async_graphql::ScalarType for Key {
    fn parse(value: async_graphql::Value) -> async_graphql::InputValueResult<Self> {
        match value {
            async_graphql::Value::String(value) => value
                .parse::<i32>()
                .map(Self)
                .map_err(async_graphql::InputValueError::custom),
            other => Err(async_graphql::InputValueError::expected_type(other)),
        }
    }

    fn to_value(&self) -> async_graphql::Value {
        async_graphql::Value::String(self.0.to_string())
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "audit_records",
    plural = "AuditRecords",
    auth = "required",
    append_only = true
)]
struct AuditRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: Key,
    label: String,
}

schema_roots! { backend: "sqlite", schema_policy: "managed", query_custom_ops: [], entities: [AuditRecord] }

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

impl MutationHook for Seen {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(event.id.clone());
            Ok(())
        })
    }
}

#[tokio::test]
async fn create_uses_the_same_key_formatter_in_both_hooks() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query("CREATE TABLE audit_records (id TEXT NOT NULL PRIMARY KEY, label TEXT NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    let mut db = graphql_orm::db::Database::<graphql_orm::SqliteBackend>::new(pool);
    let seen = Seen::default();
    db.set_mutation_hook(seen.clone());
    let schema = schema_builder(db).finish();
    let request = async_graphql::Request::new(
        r#"mutation { createAuditRecord(input: { id: "7", label: "item" }) { success } }"#,
    )
    .data(AuthSubject::new("standalone-create"));
    let response = schema.execute(request).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(*seen.0.lock().unwrap(), ["hook-7", "hook-7"]);
}

mod inherent_into {
    use super::{Key, Seen};
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "audit_records",
        plural = "AuditRecords",
        auth = "required",
        append_only = true
    )]
    struct AuditRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        id: Key,
        label: String,
    }

    impl GraphQLCreateAuditRecordInput {
        fn into(self) -> CreateAuditRecordInput {
            CreateAuditRecordInput {
                id: Key(8),
                label: self.label,
            }
        }
    }

    schema_roots! { backend: "sqlite", schema_policy: "managed", query_custom_ops: [], entities: [AuditRecord] }

    #[tokio::test]
    async fn create_uses_inherent_input_into_conversion() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE audit_records (id TEXT NOT NULL PRIMARY KEY, label TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut db = graphql_orm::db::Database::<graphql_orm::SqliteBackend>::new(pool);
        let seen = Seen::default();
        db.set_mutation_hook(seen.clone());
        let schema = schema_builder(db).finish();
        let request = async_graphql::Request::new(
            r#"mutation { createAuditRecord(input: { id: "7", label: "item" }) { success } }"#,
        )
        .data(AuthSubject::new("standalone-create"));
        let response = schema.execute(request).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(*seen.0.lock().unwrap(), ["hook-8", "hook-8"]);
    }
}
