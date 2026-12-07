use crate::persistence::{AiUsageEntryRecord, CreateAiUsageEntryRecordInput};
use crate::{
    AiError, AiScope, AiUsageAccessPolicy, AiUsageFilter, AiUsageReadAccess, AiUsageService,
    OrmAiUsageService,
};
use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::graphql::pagination::{KeysetConnectionInput, ValidatedKeysetConnection};
use graphql_orm::prelude::SqliteBackend;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Copy)]
struct FixedAccess(AiUsageReadAccess);

#[async_trait]
impl AiUsageAccessPolicy for FixedAccess {
    async fn read_access(&self, _principal: &AuthPrincipal, _scope: &AiScope) -> AiUsageReadAccess {
        self.0
    }
}

async fn database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-usage-test-v1",
            "AI usage service test",
            module.entities(),
        )
        .await
        .expect("AI usage schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI usage schema should apply");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    database
}

fn principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-a".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

async fn seed(
    database: &Database<SqliteBackend>,
    subject: &str,
    scope_id: &str,
    tenant_id: &str,
    model: &str,
) -> Uuid {
    let id = Uuid::new_v4();
    AiUsageEntryRecord::insert(
        database,
        CreateAiUsageEntryRecordInput {
            id,
            budget_reservation_id: Uuid::new_v4(),
            scope_kind: "tenant".to_owned(),
            scope_id: scope_id.to_owned(),
            tenant_id: Some(tenant_id.to_owned()),
            principal_kind: "user".to_owned(),
            principal_subject: subject.to_owned(),
            session_id: None,
            run_id: None,
            provider_kind: "openai".to_owned(),
            provider_model: model.to_owned(),
            input_tokens: 10,
            cached_input_tokens: 2,
            cache_write_input_tokens: 0,
            output_tokens: 3,
            reasoning_output_tokens: 0,
            harness_kind: None,
            provider_instance_id: None,
            tool_units: 0,
            image_units: 0,
            cost_microunits: Some(7),
            cache_savings_microunits: None,
        },
    )
    .await
    .expect("usage fact should seed through generated ORM operations");
    id
}

fn page(first: i64, after: Option<String>) -> ValidatedKeysetConnection {
    KeysetConnectionInput {
        first: Some(first),
        after,
        ..Default::default()
    }
    .validate(50, 200)
    .expect("test page should validate")
}

#[tokio::test]
async fn current_principal_and_scope_filters_are_enforced_before_pagination() {
    let database = database().await;
    let own_id = seed(&database, "alice", "tenant-a", "tenant-a", "model-a").await;
    seed(&database, "bob", "tenant-a", "tenant-a", "model-b").await;
    seed(&database, "alice", "tenant-b", "tenant-b", "model-a").await;

    let own = OrmAiUsageService::new(
        database.clone(),
        Arc::new(FixedAccess(AiUsageReadAccess::OwnPrincipal)),
    );
    let connection = own
        .usage(
            &principal("alice"),
            AiScope::new("tenant", "tenant-a").with_tenant_id("tenant-a"),
            AiUsageFilter::default(),
            page(10, None),
        )
        .await
        .expect("own usage should be readable");
    assert_eq!(connection.edges.len(), 1);
    assert_eq!(connection.edges[0].node.id, own_id);
    assert_eq!(connection.edges[0].node.principal_subject, "alice");

    let all = OrmAiUsageService::new(
        database,
        Arc::new(FixedAccess(AiUsageReadAccess::WholeScope)),
    );
    let connection = all
        .usage(
            &principal("alice"),
            AiScope::new("tenant", "tenant-a").with_tenant_id("tenant-a"),
            AiUsageFilter::default(),
            page(10, None),
        )
        .await
        .expect("whole-scope usage should be readable");
    assert_eq!(connection.edges.len(), 2);
    assert!(matches!(
        all.usage(
            &principal("alice"),
            AiScope::new("tenant", "tenant-b").with_tenant_id("tenant-b"),
            AiUsageFilter::default(),
            page(10, None),
        )
        .await,
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn usage_filters_keysets_and_denials_are_bounded() {
    let database = database().await;
    seed(&database, "alice", "tenant-a", "tenant-a", "model-a").await;
    seed(&database, "alice", "tenant-a", "tenant-a", "model-b").await;
    let scope = AiScope::new("tenant", "tenant-a").with_tenant_id("tenant-a");
    let principal = principal("alice");
    let service = OrmAiUsageService::new(
        database.clone(),
        Arc::new(FixedAccess(AiUsageReadAccess::WholeScope)),
    );

    let first = service
        .usage(
            &principal,
            scope.clone(),
            AiUsageFilter::default(),
            page(1, None),
        )
        .await
        .expect("first usage page should load");
    assert_eq!(first.edges.len(), 1);
    let second = service
        .usage(
            &principal,
            scope.clone(),
            AiUsageFilter::default(),
            page(1, Some(first.edges[0].cursor.clone())),
        )
        .await
        .expect("second usage page should load");
    assert_eq!(second.edges.len(), 1);
    assert_ne!(first.edges[0].node.id, second.edges[0].node.id);

    let filtered = service
        .usage(
            &principal,
            scope.clone(),
            AiUsageFilter::try_from(crate::AiUsageFilterInput {
                provider_model: Some("model-b".to_owned()),
                ..Default::default()
            })
            .expect("model filter should validate"),
            page(10, None),
        )
        .await
        .expect("filtered usage should load");
    assert_eq!(filtered.edges.len(), 1);
    assert_eq!(filtered.edges[0].node.provider_model, "model-b");

    let denied = OrmAiUsageService::new(database, Arc::new(FixedAccess(AiUsageReadAccess::Denied)));
    assert!(matches!(
        denied
            .usage(&principal, scope, AiUsageFilter::default(), page(10, None))
            .await,
        Err(AiError::Forbidden)
    ));
}

#[tokio::test]
async fn usage_time_filters_accept_post_2038_bounds() {
    let database = database().await;
    let service = OrmAiUsageService::new(
        database,
        Arc::new(FixedAccess(AiUsageReadAccess::WholeScope)),
    );
    let filter = AiUsageFilter::try_from(crate::AiUsageFilterInput {
        created_from: Some(2_200_000_000),
        created_to: Some(2_200_000_100),
        ..Default::default()
    })
    .unwrap();
    assert!(
        service
            .usage(
                &principal("alice"),
                AiScope::new("tenant", "tenant-a").with_tenant_id("tenant-a"),
                filter,
                page(10, None)
            )
            .await
            .is_ok()
    );
}

#[test]
fn invalid_or_unbounded_usage_filters_fail_closed() {
    assert!(
        AiUsageFilter::try_from(crate::AiUsageFilterInput {
            provider_model: Some("  ".to_owned()),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        AiUsageFilter::try_from(crate::AiUsageFilterInput {
            created_from: Some(1),
            ..Default::default()
        })
        .is_err()
    );
    assert!(
        AiUsageFilter::try_from(crate::AiUsageFilterInput {
            created_from: Some(1),
            created_to: Some(367 * 24 * 60 * 60),
            ..Default::default()
        })
        .is_err()
    );
}
