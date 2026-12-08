//! Leases on a generated create key and on the readback row expose drop timing.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use sqlx::sqlite::{SqliteTypeInfo, SqliteValueRef};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct AuditId(String, #[serde(skip)] Option<Arc<AtomicUsize>>);

// Count readback key clones separately from the key attached by the input transform.
tokio::task_local! {
    static READBACK_KEYS: Arc<AtomicUsize>;
}

impl Clone for AuditId {
    fn clone(&self) -> Self {
        if let Some(count) = &self.1 {
            count.fetch_add(1, Ordering::SeqCst);
        }
        Self(self.0.clone(), self.1.clone())
    }
}

impl Drop for AuditId {
    fn drop(&mut self) {
        if let Some(count) = &self.1 {
            count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl PartialEq for AuditId {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for AuditId {}

impl sqlx::Type<sqlx::Sqlite> for AuditId {
    fn type_info() -> SqliteTypeInfo {
        <String as sqlx::Type<sqlx::Sqlite>>::type_info()
    }
}

impl sqlx::Decode<'_, sqlx::Sqlite> for AuditId {
    fn decode(value: SqliteValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        let id = <String as sqlx::Decode<'_, sqlx::Sqlite>>::decode(value)?;
        let lease = READBACK_KEYS
            .try_with(|count| {
                count.fetch_add(1, Ordering::SeqCst);
                Arc::clone(count)
            })
            .ok();
        Ok(Self(id, lease))
    }
}

impl std::fmt::Display for AuditId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

#[async_graphql::Scalar]
impl async_graphql::ScalarType for AuditId {
    fn parse(value: async_graphql::Value) -> async_graphql::InputValueResult<Self> {
        match value {
            async_graphql::Value::String(s) => Ok(Self(s, None)),
            other => Err(async_graphql::InputValueError::expected_type(other)),
        }
    }

    fn to_value(&self) -> async_graphql::Value {
        async_graphql::Value::String(self.0.clone())
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "audit_records",
    plural = "AuditRecords",
    append_only = true,
    auth = "required",
    notify_with = "notify_create"
)]
pub struct AuditRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: AuditId,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    sequence: i32,
    label: String,
}

schema_roots! { query_custom_ops: [], entities: [AuditRecord] }

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckAt {
    AfterHook,
    OutputAuthorization,
    Notification,
}

#[derive(Default)]
struct KeyLeaseProbe {
    live_keys: Arc<AtomicUsize>,
    checks: AtomicUsize,
}

impl KeyLeaseProbe {
    fn check(&self, ctx: &async_graphql::Context<'_>, phase: CheckAt) {
        if *ctx.data_unchecked::<CheckAt>() == phase {
            assert_eq!(
                self.live_keys.load(Ordering::SeqCst),
                2,
                "the transformed input and prepared key must both hold the lease"
            );
            self.checks.fetch_add(1, Ordering::SeqCst);
        }
    }
}

struct Transform;

impl WriteInputTransform for Transform {
    fn before_create_with_context<'a>(
        &'a self,
        ctx: &'a mut WriteInputContext<'_, '_>,
        input: &'a mut (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let probe = ctx
                .graphql_ctx()
                .unwrap()
                .data_unchecked::<Arc<KeyLeaseProbe>>();
            let live_keys = &probe.live_keys;
            live_keys.fetch_add(1, Ordering::SeqCst);
            input.downcast_mut::<CreateAuditRecordInput>().unwrap().id.1 =
                Some(Arc::clone(live_keys));
            Ok(())
        })
    }
}

struct AfterHook;

impl MutationHook for AfterHook {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let ctx = ctx.unwrap();
            if matches!(event.phase, MutationPhase::After)
                && *ctx.data_unchecked::<CheckAt>() == CheckAt::AfterHook
            {
                READBACK_KEYS.with(|keys| {
                    assert_eq!(
                        keys.load(Ordering::SeqCst),
                        3,
                        "the readback row, after image, and composite hook ID key must hold the lease"
                    );
                });
                ctx.data_unchecked::<Arc<KeyLeaseProbe>>()
                    .checks
                    .fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
    }
}

struct OutputPolicy;

impl EntityPolicy for OutputPolicy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if kind == EntityAccessKind::Read && surface == EntityAccessSurface::GraphqlMutation {
                let ctx = ctx.unwrap();
                ctx.data_unchecked::<Arc<KeyLeaseProbe>>()
                    .check(ctx, CheckAt::OutputAuthorization);
            }
            Ok(true)
        })
    }
}

async fn notify_create(
    ctx: &async_graphql::Context<'_>,
    _: &sqlx::SqlitePool,
    _: &AuditRecord,
    _: ChangeAction,
) -> async_graphql::Result<()> {
    ctx.data_unchecked::<Arc<KeyLeaseProbe>>()
        .check(ctx, CheckAt::Notification);
    Ok(())
}

async fn create_with_key_lease(check_at: CheckAt) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE audit_records (
            id TEXT NOT NULL,
            sequence INTEGER NOT NULL,
            label TEXT NOT NULL,
            PRIMARY KEY (id, sequence)
        )",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut db = Database::new(pool);
    db.set_write_input_transform(Transform);
    db.set_entity_policy(OutputPolicy);
    db.set_mutation_hook(AfterHook);
    let probe = Arc::new(KeyLeaseProbe::default());
    let schema = schema_builder(db).data(Arc::clone(&probe)).finish();
    let request = async_graphql::Request::new(
        r#"mutation {
            createAuditRecord(input: { id: "audit", sequence: 1, label: "example" }) {
                success
                auditRecord { label }
            }
        }"#,
    )
    .data(AuthSubject::new("standalone-create"))
    .data(check_at);
    let readback_keys = Arc::new(AtomicUsize::new(0));
    let response = READBACK_KEYS
        .scope(Arc::clone(&readback_keys), schema.execute(request))
        .await;
    assert_eq!(readback_keys.load(Ordering::SeqCst), 0);
    assert!(response.errors.is_empty(), "{response:?}");
    assert!(probe.checks.load(Ordering::SeqCst) > 0);
    assert_eq!(probe.live_keys.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn output_authorization_keeps_the_prepared_key_alive() {
    create_with_key_lease(CheckAt::OutputAuthorization).await;
}

#[tokio::test]
async fn notification_keeps_the_prepared_key_alive() {
    create_with_key_lease(CheckAt::Notification).await;
}

#[tokio::test]
async fn after_hook_keeps_its_composite_key_alive() {
    create_with_key_lease(CheckAt::AfterHook).await;
}
