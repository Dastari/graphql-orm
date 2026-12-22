//! Projection reads and subscriptions on disposable PostgreSQL and SQL Server databases.

#![cfg(any(feature = "postgres", feature = "_mssql"))]

use std::sync::Arc;

use graphql_orm::graphql::orm::{AuthorizedScanConfig, OrmSchemaModule, SchemaPolicy};
use graphql_orm_ai::*;
use uuid::Uuid;

#[path = "support/admin_projections.rs"]
mod admin_projections;
#[path = "support/durable_database.rs"]
mod durable_database;
#[path = "support/projection_changed.rs"]
mod projection_changed;
#[path = "support/projection_fixtures.rs"]
mod projection_fixtures;
#[path = "support/projection_surfaces.rs"]
mod projection_surfaces;
#[path = "support/usage_projections.rs"]
mod usage_projections;
use durable_database::{apply_parity_migration, owned_database};
use projection_fixtures::*;
#[path = "support/projection_tenants.rs"]
mod projection_tenants;

mod host {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "notes",
            plural = "Notes",
            schema_policy = "external_read_only",
            mutations = false,
            subscriptions = false
        )
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            backend = "mssql",
            table = "notes",
            plural = "Notes",
            schema_policy = "external_read_only",
            mutations = false,
            subscriptions = false
        )
    )]
    pub struct Note {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: i64,
    }
}

#[cfg(feature = "_mssql")]
mod single {
    use super::*;

    graphql_orm::schema_roots! {
        backend: "mssql",
        schema_policy: "external_writable",
        entities: [AiSessionSummary, AiRunSummary, AiMessageSummary, AiAttachmentSummary, AiApprovalSummary],
    }
}

mod composed {
    use super::host::*;
    use super::*;

    macro_rules! projection_schema {
        ($backend:tt) => {
            graphql_orm::compose_schema_roots! {
                root_sets: {
                    host: {
                        backend: $backend,
                        source_label: "host",
                        schema_policy: "external_read_only",
                        generated_mutations: "none",
                        generated_subscriptions: "none",
                        entities: [Note],
                    },
                    ai: {
                        backend: $backend,
                        source_label: "ai",
                        schema_policy: "external_read_only",
                        generated_mutations: "none",
                        generated_subscriptions: "all",
                        entities: [AiSessionSummary, AiRunSummary, AiMessageSummary, AiAttachmentSummary, AiApprovalSummary],
                    },
                },
            }
        }
    }
    #[cfg(feature = "postgres")]
    projection_schema!("postgres");
    #[cfg(feature = "_mssql")]
    projection_schema!("mssql");
}

#[tokio::test]
async fn owned_projection_reads_enforce_current_authority() {
    let Some((server, database)) = owned_database().await else {
        return;
    };
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-projection-v1",
            "Projection parity",
            AiSchemaModule.entities(),
        )
        .await
        .expect("plan AI tables");
    apply_parity_migration(&server, &database, &plan).await;
    seed(&database).await;
    admin_projections::check_backing_access(database.clone(), true).await;
    admin_projections::check_backing_access(database.clone(), false).await;
    admin_projections::check_provider_validation(database.clone()).await;
    admin_projections::check(database.clone()).await;
    usage_projections::check(database.clone()).await;
    // SQL Server's default collation can admit this row to the SQL scan.
    // The exact Rust owner comparison must still exclude it and its children.
    let upper = Uuid::from_u128(0xc1);
    session(&database, upper, "ALICE", "p1", "active", None).await;
    message(&database, Uuid::from_u128(0x2c1), upper, None, 4).await;

    let access = Arc::new(SwitchableAccess::default());
    #[cfg(feature = "_mssql")]
    {
        // Also exercise a service handle with read-only entities in one root set.
        let mut service = database
            .clone()
            .with_authorized_scan_config(AuthorizedScanConfig::new([8; 32], 2, 4));
        AiProjectionPolicy::install_with(
            &mut service,
            AiProjectionPolicyConfig::new(access.clone()).with_approvals(access.clone()),
            HostEntityPolicy,
            HostRowPolicy,
        )
        .unwrap();
        let single = single::schema_builder(service).finish();
        check_approvals(&single, &access).await;
    }
    #[cfg(feature = "postgres")]
    let read_only = database
        .clone()
        .with_schema_policy(SchemaPolicy::ExternalReadOnly);
    #[cfg(feature = "_mssql")]
    let read_only = {
        // The composed set verifies the pool access mode as well as the handle policy.
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado(&server.connection_string)
            .await
            .expect("open read-only pool on the owned server");
        graphql_orm::prelude::Database::<AiOrmBackend>::builder(pool)
            .schema_policy(SchemaPolicy::ExternalReadOnly)
            .build()
    };
    let host = read_only.clone().with_source_label("host");
    let mut ai = read_only
        .with_source_label("ai")
        .with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 2, 4));
    #[cfg(feature = "_mssql")]
    AiProjectionPolicy::install_with(
        &mut ai,
        AiProjectionPolicyConfig::new(access.clone()).with_approvals(access.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    #[cfg(feature = "postgres")]
    let resolver = Arc::new(projection_changed::Resolver::default());
    #[cfg(feature = "postgres")]
    projection_changed::enable(&mut ai, access.clone(), resolver.clone());
    let schema = composed::try_schema_builder(composed::RootSetDatabases { host, ai })
        .unwrap()
        .finish();
    projection_surfaces::check(
        &schema,
        &composed::ai::graphql_orm_entity_metadata(),
        composed::graphql_orm_operation_catalog(),
        composed::graphql_orm_semantic_catalog(),
    )
    .await;
    check_approvals(&schema, &access).await;

    let query = format!(
        r#"{{
        aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }}
        aiRunSummaries({PAGE}) {{ edges {{ node {{ id }} }} }}
        aiMessageSummaries({PAGE}) {{ edges {{ node {{ id }} }} }}
        aiAttachmentSummaries({PAGE}) {{ edges {{ node {{ id }} }} }}
        aiSessionSummary(id: "{ALICE_SESSION}") {{
            attachments {{ edges {{ node {{ id }} }} }}
            messages {{ edges {{ node {{ id run {{ session {{ id }} }} }} }} }}
        }}
    }}"#
    );
    let alice = ok_json(schema.execute(as_caller(&query, "alice")).await);
    assert_eq!(
        ids(&alice["aiSessionSummaries"]),
        set(&[ALICE_SESSION, ALICE_SECOND_SESSION])
    );
    assert_eq!(ids(&alice["aiRunSummaries"]), set(&[ALICE_RUN]));
    assert_eq!(
        ids(&alice["aiMessageSummaries"]),
        set(&[ALICE_MESSAGE, ALICE_SECOND_MESSAGE])
    );
    assert_eq!(
        ids(&alice["aiAttachmentSummaries"]),
        set(&[ALICE_ATTACHMENT])
    );
    let session = &alice["aiSessionSummary"];
    assert_eq!(ids(&session["attachments"]), set(&[ALICE_ATTACHMENT]));
    assert_eq!(
        session["messages"]["edges"][0]["node"]["run"]["session"]["id"],
        ALICE_SESSION.to_string()
    );
    let other = ok_json(schema.execute(as_caller(&query, "ALICE")).await);
    assert_eq!(ids(&other["aiSessionSummaries"]), set(&[upper]));
    assert!(other["aiSessionSummary"].is_null());
    let token = ok_json(
        schema
            .execute(as_principal(&query, api_token("alice")))
            .await,
    );
    assert!(ids(&token["aiSessionSummaries"]).is_empty());
    access
        .denied_tenants
        .lock()
        .unwrap()
        .insert("tenant-1".to_owned());
    let revoked = ok_json(schema.execute(as_caller(&query, "alice")).await);
    for root in [
        "aiSessionSummaries",
        "aiRunSummaries",
        "aiMessageSummaries",
        "aiAttachmentSummaries",
    ] {
        assert!(ids(&revoked[root]).is_empty(), "{root}");
    }
    access.denied_tenants.lock().unwrap().clear();
    seed_scan_pressure(&database).await;
    check_scan_budget(&schema).await;

    // SQL Server requires a separate pool for an external_read_only root set.
    // Use the writer bus in a single external_writable schema for delivery.
    #[cfg(feature = "_mssql")]
    let (schema, resolver) = {
        let mut service = database.clone();
        let resolver = Arc::new(projection_changed::Resolver::default());
        projection_changed::enable(&mut service, access.clone(), resolver.clone());
        (single::schema_builder(service).finish(), resolver)
    };
    projection_changed::service_changes(&schema, &database, &access, &resolver).await;
}

/// The crate alone separates tenants: the host policy here allows everything.
#[tokio::test]
async fn owned_projection_reads_and_streams_isolate_tenants() {
    let Some((server, database)) = owned_database().await else {
        return;
    };
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-projection-tenants-v1",
            "Projection tenant parity",
            AiSchemaModule.entities(),
        )
        .await
        .expect("plan AI tables");
    apply_parity_migration(&server, &database, &plan).await;
    projection_tenants::seed_tenants(&database).await;

    #[cfg(feature = "postgres")]
    let read_only = database
        .clone()
        .with_schema_policy(SchemaPolicy::ExternalReadOnly);
    #[cfg(feature = "_mssql")]
    let read_only = {
        let pool = graphql_orm::db::mssql::MssqlPool::connect_ado(&server.connection_string)
            .await
            .expect("open read-only pool on the owned server");
        graphql_orm::prelude::Database::<AiOrmBackend>::builder(pool)
            .schema_policy(SchemaPolicy::ExternalReadOnly)
            .build()
    };
    let compose = |ai| {
        let host = read_only.clone().with_source_label("host");
        composed::try_schema_builder(composed::RootSetDatabases { host, ai })
            .unwrap()
            .finish()
    };
    let (wide, tight, access) =
        projection_tenants::permissive(read_only.clone().with_source_label("ai"));
    projection_tenants::check_reads(&compose(wide), &compose(tight), &database, &access).await;

    // SQL Server delivers events only from the writer's own pool.
    #[cfg(feature = "postgres")]
    let mut ai = read_only.clone().with_source_label("ai");
    #[cfg(feature = "_mssql")]
    let mut ai = database.clone();
    let resolver = projection_tenants::subscribable(&mut ai);
    #[cfg(feature = "postgres")]
    let schema = compose(ai);
    #[cfg(feature = "_mssql")]
    let schema = single::schema_builder(ai).finish();
    projection_tenants::check_changed(&schema, &database, &resolver).await;
}
