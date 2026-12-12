//! Durable AI runtime contracts on repository-owned databases.

#![cfg(any(feature = "postgres", feature = "_mssql"))]

use std::sync::Arc;
use std::time::Duration as StdDuration;

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, Clock,
    CurrentPrincipalResolver, FixedClock, MfaAcceptance, PrincipalReference, RecentMfaPolicy,
    ResolvedPrincipal, SessionAssurance, SessionContext, SystemClock,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::OrmSchemaModule;
#[cfg(feature = "postgres")]
use graphql_orm::graphql::orm::{ApplyOptions, Entity};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
#[cfg(any(feature = "postgres", feature = "provider-openai-core"))]
use graphql_orm::prelude::Database;
use graphql_orm_ai::*;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

#[path = "../support/durable_database.rs"]
mod durable_database;
mod fixtures;
#[cfg(feature = "_mssql")]
mod mssql_run_candidates;
#[cfg(feature = "postgres")]
use durable_database::OwnedPostgres;
use durable_database::{apply_parity_migration, owned_database};
#[cfg(feature = "postgres")]
use fixtures::{
    CreateLegacyAiRunRecordInput, LegacyAiRunRecord, LegacyAiRuntimeRecoveryRecord,
    LegacyProviderBackgroundSubmissionRecord, LegacyProviderWebhookReceiptRecord,
};
use fixtures::{
    CreatePostgresRestoreAttachmentArtifactSeedInput, CreatePostgresRestoreAttachmentSeedInput,
    CreatePostgresRestoreAttachmentSessionSeedInput, PostgresRestoreAttachmentArtifactSeed,
    PostgresRestoreAttachmentSeed, PostgresRestoreAttachmentSessionSeed,
};

#[cfg(feature = "provider-openai-core")]
use base64::Engine;
#[cfg(feature = "provider-openai-core")]
use base64::engine::general_purpose::STANDARD;
#[cfg(feature = "provider-openai-core")]
use hmac::{Hmac, Mac};
#[cfg(feature = "provider-openai-core")]
use secrecy::SecretString;
#[cfg(feature = "provider-openai-core")]
use sha2::Sha256;

#[path = "../support/broker_entity_parity.rs"]
#[cfg(feature = "postgres")]
mod broker_entity_parity;

struct AllowAll;

#[async_trait]
impl AiAccessPolicy for AllowAll {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("postgres-parity", "postgres-parity-v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("postgres-parity", "postgres-parity-v1")
    }
}

struct ProtectionPolicy;

#[async_trait]
impl AiContentProtectionPolicyResolver for ProtectionPolicy {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

struct ParityPrincipalResolver {
    principal: AuthPrincipal,
    clock: Arc<FixedClock>,
}

#[async_trait]
impl CurrentPrincipalResolver for ParityPrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        if reference != &self.principal.reference() {
            return Err(agql_auth::AuthError::Forbidden);
        }
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
    }
}

struct AllowSkills;

#[async_trait]
impl AiSkillAccessPolicy for AllowSkills {
    async fn can_access_skill(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSkillAction,
    ) -> bool {
        true
    }
}

struct AllowRules;

#[async_trait]
impl AiRuleAccessPolicy for AllowRules {
    async fn can_access_rule(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiRuleAction,
    ) -> bool {
        true
    }
}

struct ExactRuleHierarchy;

#[async_trait]
impl AiRuleHierarchyResolver for ExactRuleHierarchy {
    async fn hierarchy(
        &self,
        _principal: &AuthPrincipal,
        target_scope: &AiScope,
    ) -> Result<Vec<AiScope>, AiError> {
        Ok(vec![target_scope.clone()])
    }
}

#[cfg(feature = "provider-openai-core")]
struct PostgresWebhookSecrets(SecretRef, String);

#[cfg(feature = "provider-openai-core")]
#[async_trait]
impl AiSecretStore for PostgresWebhookSecrets {
    async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
        if reference == &self.0 {
            Ok(SecretString::from(self.1.clone()))
        } else {
            Err(SecretError::Unavailable)
        }
    }

    async fn put(
        &self,
        _reference: Option<&SecretRef>,
        _value: SecretString,
    ) -> Result<SecretRef, SecretError> {
        Err(SecretError::ReadOnly)
    }

    async fn delete(&self, _reference: &SecretRef) -> Result<(), SecretError> {
        Err(SecretError::ReadOnly)
    }
}

#[cfg(feature = "provider-openai-core")]
async fn verify_webhook_receipt_parity(database: &Database<AiOrmBackend>, now: OffsetDateTime) {
    let reference = SecretRef::parse("openai/postgres-webhook-parity")
        .expect("webhook secret reference should validate");
    let secret = "synthetic-postgres-webhook-secret";
    let verifier = OpenAiWebhookVerifier::new(
        "postgres-parity-profile",
        reference.clone(),
        Arc::new(PostgresWebhookSecrets(reference, secret.to_owned())),
        Arc::new(FixedClock::new(now)),
    )
    .expect("PostgreSQL webhook verifier should build");
    let timestamp = now.unix_timestamp();
    let body = format!(
        r#"{{"id":"evt_postgres_parity","type":"response.completed","created_at":{},"data":{{"id":"resp_postgres_parity"}}}}"#,
        timestamp.saturating_sub(1)
    );
    let webhook_id = "delivery_postgres_parity";
    let mut signed = format!("{webhook_id}.{timestamp}.").into_bytes();
    signed.extend_from_slice(body.as_bytes());
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .expect("synthetic webhook secret should validate");
    mac.update(&signed);
    let signature = STANDARD.encode(mac.finalize().into_bytes());
    let headers =
        OpenAiWebhookHeaders::new(webhook_id, timestamp.to_string(), format!("v1,{signature}"))
            .expect("PostgreSQL webhook headers should validate");
    let event = verifier
        .verify(&headers, body.as_bytes())
        .await
        .expect("PostgreSQL webhook signature should verify");
    let receipts = OrmAiProviderWebhookReceiptService::new(database.clone())
        .with_entity_fallback(AiTrustedWorkerEntityFallback::AllowRepository);
    let first_receipts = receipts.clone();
    let first_event = event.clone();
    let second_receipts = receipts.clone();
    let second_event = event.clone();
    let (first, second) = tokio::join!(
        first_receipts.record(&first_event),
        second_receipts.record(&second_event)
    );
    let outcomes = [
        first.expect("first PostgreSQL webhook intake should succeed"),
        second.expect("second PostgreSQL webhook intake should succeed"),
    ];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, AiProviderWebhookReceiptOutcome::Recorded))
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| matches!(outcome, AiProviderWebhookReceiptOutcome::AlreadyRecorded))
            .count(),
        1
    );
}

fn rule_deployment_limits() -> AiRuleDeploymentLimits {
    AiRuleDeploymentLimits::new(
        4,
        AiRuleConstraints {
            enabled: true,
            maximum_classification: DataClassification::Restricted,
            maximum_tool_maturity: ToolMaturity::SupervisedWrite,
            approval_requirement: AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: None,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: true,
            allow_byok: true,
            budget: AiRuleBudgetCeilings {
                maximum_steps: Some(100),
                maximum_duration_seconds: Some(3_600),
                maximum_output_tokens: Some(32_000),
                maximum_cost_microunits: Some(10_000_000),
                maximum_provider_calls: Some(100),
                maximum_tool_units: Some(100),
                maximum_web_search_calls: Some(4),
                maximum_image_units: Some(10),
            },
        },
    )
    .expect("PostgreSQL rule deployment limits should validate")
}

fn principal(now: OffsetDateTime) -> AuthPrincipal {
    let assurance = SessionAssurance::new(
        now,
        ["otp", "pwd"],
        Some("urn:durable-parity:loa:2".to_owned()),
        Some("postgres-parity".to_owned()),
        MfaAcceptance::Satisfied,
    )
    .expect("test assurance should validate");
    AuthPrincipal::from(
        AuthUser::new("postgres-parity-owner".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default().with_assurance(assurance))
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                auth_time: Some(now.unix_timestamp()),
                amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                acr: Some("urn:durable-parity:loa:2".to_owned()),
                tenant_id: Some("durable-parity-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

/// A database created at schema module 0.72.0 holds the provider webhook-receipt
/// index under PostgreSQL's truncated 63-byte name. Upgrading replaces exactly
/// that index once with the bounded name, then re-plans empty.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_upgrade_replaces_the_truncated_webhook_receipt_index_once() {
    use graphql_orm::graphql::orm::{
        ManagedTableSet, MigrationStep, OwnedSchemaModel, PlanOptions, SchemaModuleCatalog,
    };
    const TABLE: &str = "graphql_orm_ai_provider_webhook_receipts";
    const OLD_NAME: &str = "idx_graphql_orm_ai_provider_webhook_receipts_provider_kind_provider_profile_id_provider_response_id_state";

    let Some(container) = OwnedPostgres::start().expect("owned PostgreSQL should start") else {
        return;
    };
    let database = Database::<AiOrmBackend>::connect_postgres(container.connection_url())
        .await
        .expect("ORM should connect only to the owned container");
    let module = AiSchemaModule;
    let catalog = SchemaModuleCatalog::compose(&[&module]).expect("AI module should compose");
    let bounded = catalog
        .schema_model()
        .tables
        .iter()
        .find(|table| table.table_name == TABLE)
        .and_then(|table| table.indexes.iter().find(|index| index.columns.len() == 4))
        .map(|index| index.name.to_owned())
        .expect("bounded webhook-receipt index");
    let initial = database
        .schema()
        .plan_migration_to_entities("ai-upgrade-v1", "AI module", module.entities())
        .await
        .expect("AI module should plan");
    database
        .schema()
        .apply_migration(&initial, ApplyOptions::default())
        .await
        .expect("AI module should apply");

    // Reproduce the module 0.72.0 state: the index was created under its full
    // 105-byte name, which PostgreSQL stored truncated to 63 bytes.
    graphql_orm::sqlx::query(&format!("DROP INDEX \"{bounded}\""))
        .execute(database.pool())
        .await
        .expect("bounded index should drop");
    graphql_orm::sqlx::query(&format!(
        "CREATE INDEX \"{OLD_NAME}\" ON {TABLE} (provider_kind, provider_profile_id, provider_response_id, state)"
    ))
    .execute(database.pool())
    .await
    .expect("module 0.72.0 index should create under its truncated name");
    let truncated = &OLD_NAME[..63];
    let names = |pool: graphql_orm::sqlx::PgPool| async move {
        graphql_orm::sqlx::query_as::<_, (String,)>(
            "SELECT indexname FROM pg_indexes WHERE tablename = $1 ORDER BY indexname",
        )
        .bind(TABLE)
        .fetch_all(&pool)
        .await
        .expect("index names should read")
        .into_iter()
        .map(|row| row.0)
        .collect::<Vec<_>>()
    };
    let before = names(database.pool().clone()).await;
    assert!(before.iter().any(|name| name == truncated), "{before:?}");
    assert!(!before.contains(&bounded), "{before:?}");

    let upgrade = database
        .schema()
        .plan_migration_to_entities("ai-upgrade-v2", "bounded index name", module.entities())
        .await
        .expect("upgrade should plan");
    let steps = upgrade
        .steps
        .iter()
        .map(|step| &step.step)
        .collect::<Vec<_>>();
    assert_eq!(steps.len(), 2, "{:?}", upgrade.statements);
    assert!(steps.iter().any(|step| matches!(
        step,
        MigrationStep::DropIndex { table_name, index_name }
            if table_name == TABLE && index_name == truncated
    )));
    assert!(steps.iter().any(|step| matches!(
        step,
        MigrationStep::CreateIndex { table_name, index }
            if table_name == TABLE && index.name == bounded
    )));
    database
        .schema()
        .apply_migration(&upgrade, ApplyOptions::default())
        .await
        .expect_err("the default gate refuses the index drop");
    let options = module.admit_index_replacements(&upgrade, ApplyOptions::default());
    assert!(options.allow_destructive);
    database
        .schema()
        .apply_migration(&upgrade, options)
        .await
        .expect("upgrade should apply");
    graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
        database.clone(),
        std::sync::Arc::new(agql_auth::SystemClock),
    )
    .readiness_proof()
    .await
    .expect("a test store should record its first live epoch");
    let after = names(database.pool().clone()).await;
    assert!(after.contains(&bounded), "{after:?}");
    assert!(!after.iter().any(|name| name == truncated), "{after:?}");
    let replan = database
        .schema()
        .plan_migration_to_entities("ai-upgrade-v3", "replan", module.entities())
        .await
        .expect("upgraded module should re-plan");
    assert!(
        replan.steps.is_empty(),
        "{:?}",
        &replan.steps[..replan.steps.len().min(5)]
    );
    let ownership = ManagedTableSet::new(
        module
            .entities()
            .iter()
            .map(|entity| entity.table_name.to_owned()),
    )
    .expect("AI tables form a managed set");
    let owned = database
        .schema()
        .plan_owned_migration(
            "ai-upgrade-owned",
            "certify",
            &OwnedSchemaModel::from(&catalog.schema_model()),
            &ownership,
            PlanOptions::strict(),
        )
        .await
        .expect("upgraded module should plan as an owned migration");
    assert!(owned.steps().is_empty(), "{:?}", owned.statements());
}

/// A strict owned plan of the composed AI module re-plans empty on PostgreSQL:
/// no identifier is truncated, so certification sees no drift.
/// A store at schema module 0.81.0 has no unique index on context-checkpoint
/// positions. When a key already repeats, the 0.82.0 upgrade is refused with a
/// typed error before any statement runs, and applies once the row is resolved.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_upgrade_refuses_repeated_unique_keys_before_any_ddl() {
    use graphql_orm::graphql::orm::{MigrationStep, SchemaModuleCatalog, UniqueIndexDuplicates};
    const TABLE: &str = "graphql_orm_ai_context_checkpoints";
    const ADDED: [(&str, &[&str]); 3] = [
        ("graphql_orm_ai_approvals", &["tool_call_id"]),
        (
            "graphql_orm_ai_run_attempts",
            &["run_id", "lease_generation"],
        ),
        (TABLE, &["session_id", "through_sequence"]),
    ];

    let Some(container) = OwnedPostgres::start().expect("owned PostgreSQL should start") else {
        return;
    };
    let database = Database::<AiOrmBackend>::connect_postgres(container.connection_url())
        .await
        .expect("ORM should connect only to the owned container");
    let module = AiSchemaModule;
    let catalog = SchemaModuleCatalog::compose(&[&module]).expect("AI module should compose");
    let model = catalog.schema_model();
    let names = ADDED
        .iter()
        .map(|(table, columns)| {
            model
                .tables
                .iter()
                .find(|candidate| candidate.table_name == *table)
                .and_then(|table| {
                    table
                        .indexes
                        .iter()
                        .find(|index| index.is_unique && index.columns == *columns)
                })
                .map(|index| index.name.to_owned())
                .expect("added unique index should be declared")
        })
        .collect::<Vec<_>>();
    let initial = database
        .schema()
        .plan_migration_to_entities("ai-unique-v1", "AI module", module.entities())
        .await
        .expect("AI module should plan");
    database
        .schema()
        .apply_migration(&initial, ApplyOptions::default())
        .await
        .expect("AI module should apply");
    for name in &names {
        graphql_orm::sqlx::query(&format!("DROP INDEX \"{name}\""))
            .execute(database.pool())
            .await
            .expect("added unique index should drop");
    }
    let session_id = Uuid::new_v4();
    let insert = |through_sequence: i64| {
        let pool = database.pool().clone();
        async move {
            let id = Uuid::new_v4();
            graphql_orm::sqlx::query(&format!(
                "INSERT INTO {TABLE} (id, session_id, through_sequence, source_hash, \
                 token_estimate, provider_kind, provider_model, protected_summary) \
                 VALUES ($1, $2, $3, 'source', 1, 'mock', 'upgrade-test', '{{}}'::jsonb)"
            ))
            .bind(id)
            .bind(session_id)
            .bind(through_sequence)
            .execute(&pool)
            .await
            .map(|_| id)
        }
    };
    insert(7).await.expect("first checkpoint should insert");
    let duplicate = insert(7)
        .await
        .expect("a 0.81.0 store accepts the repeated key");
    let present = |pool: graphql_orm::sqlx::PgPool, names: Vec<String>| async move {
        graphql_orm::sqlx::query_as::<_, (i64,)>(
            "SELECT COUNT(*) FROM pg_indexes WHERE indexname = ANY($1)",
        )
        .bind(names)
        .fetch_one(&pool)
        .await
        .expect("index catalogue should read")
        .0
    };

    let upgrade = database
        .schema()
        .plan_migration_to_entities("ai-unique-v2", "unique indexes", module.entities())
        .await
        .expect("upgrade should plan");
    assert_eq!(upgrade.steps.len(), 3, "{:?}", upgrade.statements);
    assert!(upgrade.steps.iter().all(|step| matches!(
        &step.step,
        MigrationStep::CreateIndex { index, .. } if index.is_unique
    )));
    let refused = database
        .schema()
        .apply_migration(&upgrade, ApplyOptions::default())
        .await
        .expect_err("repeated keys must refuse the upgrade");
    let duplicates = UniqueIndexDuplicates::from_error(&refused)
        .unwrap_or_else(|| panic!("refusal should be typed: {refused:?}"));
    assert_eq!(duplicates.table, TABLE);
    assert_eq!(duplicates.columns, ["session_id", "through_sequence"]);
    assert_eq!(present(database.pool().clone(), names.clone()).await, 0);
    assert_eq!(
        database
            .schema()
            .current_version()
            .await
            .expect("version should read"),
        Some("ai-unique-v1".to_owned())
    );

    graphql_orm::sqlx::query(&format!("DELETE FROM {TABLE} WHERE id = $1"))
        .bind(duplicate)
        .execute(database.pool())
        .await
        .expect("duplicate checkpoint should delete");
    database
        .schema()
        .apply_migration(&upgrade, ApplyOptions::default())
        .await
        .expect("a clean store should upgrade");
    assert_eq!(present(database.pool().clone(), names).await, 3);
    assert!(
        insert(7).await.is_err(),
        "the unique index should hold for new rows"
    );
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_ai_schema_module_owned_replan_is_empty() {
    let Some(container) = OwnedPostgres::start().expect("owned PostgreSQL should start") else {
        return;
    };
    let database = Database::<AiOrmBackend>::connect_postgres(container.connection_url())
        .await
        .expect("ORM should connect only to the owned container");
    let module = AiSchemaModule;
    let catalog = graphql_orm::graphql::orm::SchemaModuleCatalog::compose(&[&module])
        .expect("AI module should compose");
    let target = graphql_orm::graphql::orm::OwnedSchemaModel::from(&catalog.schema_model());
    let ownership = graphql_orm::graphql::orm::ManagedTableSet::new(
        module
            .entities()
            .iter()
            .map(|entity| entity.table_name.to_owned()),
    )
    .expect("AI tables form a managed set");
    let plan = database
        .schema()
        .plan_owned_migration(
            "ai-owned-v1",
            "graphql-orm-ai owned PostgreSQL module",
            &target,
            &ownership,
            graphql_orm::graphql::orm::PlanOptions::strict(),
        )
        .await
        .expect("AI module should plan as an owned PostgreSQL migration");
    database
        .schema()
        .apply_owned_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI module should apply to the owned PostgreSQL database");
    let replan = database
        .schema()
        .plan_owned_migration(
            "ai-owned-v2",
            "graphql-orm-ai owned PostgreSQL re-plan",
            &target,
            &ownership,
            graphql_orm::graphql::orm::PlanOptions::strict(),
        )
        .await
        .expect("AI module should re-plan");
    assert!(replan.steps().is_empty(), "{:?}", replan.statements());
}

#[tokio::test]
async fn owned_database_runs_generated_migration_sessions_skills_rules_and_fencing() {
    let Some((container, database)) = owned_database().await else {
        return;
    };
    let module = AiSchemaModule;
    #[cfg(feature = "postgres")]
    {
        let mut prior_entities = module
            .entities()
            .iter()
            .copied()
            .filter(|entity| {
                !matches!(
                    entity.table_name,
                    "graphql_orm_ai_provider_background_submissions"
                        | "graphql_orm_ai_provider_webhook_receipts"
                )
            })
            .collect::<Vec<_>>();
        prior_entities.push(LegacyProviderBackgroundSubmissionRecord::metadata());
        prior_entities.push(LegacyProviderWebhookReceiptRecord::metadata());
        let prior_migration = database
            .schema()
            .plan_migration_to_entities(
                "ai-postgres-parity-v047",
                "graphql-orm-ai prior disposable PostgreSQL parity",
                &prior_entities,
            )
            .await
            .expect("prior generated AI schema should plan for PostgreSQL");
        apply_parity_migration(&container, &database, &prior_migration).await;
        graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
            database.clone(),
            std::sync::Arc::new(agql_auth::SystemClock),
        )
        .readiness_proof()
        .await
        .expect("a test store should record its first live epoch");
    }
    let migration = database
        .schema()
        .plan_migration_to_entities(
            "ai-durable-parity-v048",
            "graphql-orm-ai current disposable database parity",
            module.entities(),
        )
        .await
        .expect("current generated AI schema should plan for database");
    apply_parity_migration(&container, &database, &migration).await;
    #[cfg(feature = "_mssql")]
    {
        let replan = database
            .schema()
            .plan_migration_to_entities(
                "ai-durable-parity-replan",
                "SQL Server schema catalog round trip",
                module.entities(),
            )
            .await
            .expect("SQL Server should recognize the provisioned metadata");
        assert!(
            replan.steps.is_empty(),
            "{:?}",
            &replan.steps[..replan.steps.len().min(5)]
        );
    }
    graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
        database.clone(),
        std::sync::Arc::new(agql_auth::SystemClock),
    )
    .readiness_proof()
    .await
    .expect("a test store should record its first live epoch");

    let restore_attachment_session_id = Uuid::new_v4();
    let restore_attachment_id = Uuid::new_v4();
    PostgresRestoreAttachmentSessionSeed::insert(
        &database,
        CreatePostgresRestoreAttachmentSessionSeedInput {
            id: restore_attachment_session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "durable-restore-attachment".to_owned(),
            tenant_id: Some("tenant-1".to_owned()),
            scope_kind: "project".to_owned(),
            scope_id: "durable-restore".to_owned(),
            title: "database restore attachment".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: 1_900_000_000,
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("database restore attachment parent should insert");
    PostgresRestoreAttachmentSeed::insert(
        &database,
        CreatePostgresRestoreAttachmentSeedInput {
            id: restore_attachment_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "durable-restore-attachment".to_owned(),
            session_id: restore_attachment_session_id,
            blob_reference: Some("ai-attachments/objects/postgres/attachment".to_owned()),
            safe_filename: "postgres.txt".to_owned(),
            declared_mime: Some("text/plain".to_owned()),
            detected_mime: Some("text/plain".to_owned()),
            expected_byte_count: Some(7),
            byte_count: Some(7),
            sha256: Some("0".repeat(64)),
            upload_expires_at: Some(2_000_000_000),
            quarantine_state: "released".to_owned(),
            scan_state: "clean".to_owned(),
            processing_state: "complete".to_owned(),
            scanner_version: Some("durable-restore-scanner".to_owned()),
            acceptance_policy_version: Some("durable-restore-policy".to_owned()),
            finalized_at: Some(1_900_000_000),
        },
    )
    .await
    .expect("database restore attachment should insert");
    PostgresRestoreAttachmentArtifactSeed::insert(
        &database,
        CreatePostgresRestoreAttachmentArtifactSeedInput {
            id: Uuid::new_v4(),
            attachment_id: restore_attachment_id,
            artifact_kind: "extracted_text".to_owned(),
            blob_reference: Some("ai-attachments/objects/postgres/artifact".to_owned()),
            detected_mime: Some("text/plain".to_owned()),
            byte_count: 7,
            sha256: Some("1".repeat(64)),
        },
    )
    .await
    .expect("database restore attachment artifact should insert");

    let restore_budget_limits = AiBudgetPolicyManagementLimits::new(
        AiBudgetAmounts {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            tool_units: 1_000_000,
            image_units: 1_000_000,
            cost_microunits: 1_000_000,
            runs: 1_000_000,
        },
        100,
    )
    .expect("restore budget-policy limits should validate");
    let restore_pricing_limits = AiPricingCatalogManagementLimits::new(1_000_000, 1_000_000, 100)
        .expect("restore pricing limits should validate")
        .with_maximum_builtin_tool_microunits_per_call(1_000_000);
    let restore_policy_limits = AiRestorePolicyAuditLimits::new(
        restore_budget_limits,
        restore_pricing_limits,
        10_000,
        10_000,
        100_000,
    )
    .expect("restore policy-audit limits should validate");
    let restore_attachment_limits = AiRestoreAttachmentMetadataAuditLimits::new(
        AiAttachmentServiceLimits::default(),
        10_000,
        10_000,
    )
    .expect("restore attachment metadata-audit limits should validate");
    let collected = OrmAiRestoreFactCollector::new(database.clone())
        .with_policy_audits(restore_policy_limits)
        .with_attachment_metadata_audit(restore_attachment_limits)
        .collect("durable-parity-module-fingerprint")
        .await
        .expect("bounded restore facts should collect through generated database ORM queries");
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::RunRecoveryClassification),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentObjectBytes),
        Some(&AiRestoreAuditStatus::NotImplemented)
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::BudgetPolicies),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::PricingPolicies),
        Some(&AiRestoreAuditStatus::Complete)
    );

    let now = OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp())
        .expect("current whole-second test time should validate");
    let clock = Arc::new(FixedClock::new(now));
    let sessions = OrmAiSessionService::new(
        database.clone(),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    )
    .with_clock(clock.clone());
    let principal = principal(now);
    #[cfg(feature = "provider-openai-core")]
    verify_webhook_receipt_parity(&database, now).await;
    let session = sessions
        .create_session(
            &principal,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "durable-parity".to_owned(),
                    id: "scope-1".to_owned(),
                    tenant_id: Some("durable-parity-tenant".to_owned()),
                },
                title: Some("Disposable database parity".to_owned()),
            },
        )
        .await
        .expect("session should be inserted through generated ORM APIs");
    let queued = sessions
        .send_message(
            &principal,
            SendAiMessageInput {
                session_id: session.id,
                text: "Synthetic database parity message".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("message, block, event, inbox fact, and run should commit atomically");
    use futures::StreamExt as _;

    let subscription = OrmAiSubscriptionService::new(
        Arc::new(
            OrmAiSessionService::new(
                database.clone(),
                Arc::new(AllowAll),
                Arc::new(ProtectionPolicy),
                Arc::new(DatabaseManagedContentProtector),
            )
            .with_clock(clock.clone()),
        ),
        Arc::new(ParityPrincipalResolver {
            principal: principal.clone(),
            clock: clock.clone(),
        }),
    );
    let mut events = subscription
        .session_events(principal.clone(), AiSessionId(session.id), 0)
        .await
        .expect("owner should open the durable stream");
    let frame = tokio::time::timeout(StdDuration::from_secs(5), events.next())
        .await
        .expect("durable replay should finish within the test bound")
        .expect("the stream should replay an event")
        .expect("authorized event should be readable");
    assert_eq!(
        frame
            .event
            .expect("durable event should be present")
            .sequence,
        1
    );
    drop(events);

    let AuthPrincipal::User(owner) = &principal else {
        unreachable!("the fixture principal is a user");
    };
    for alias in [owner.user_id.to_uppercase(), format!("{} ", owner.user_id)] {
        let mut other = owner.clone();
        other.user_id = alias;
        let page = KeysetConnectionInput {
            first: Some(10),
            ..Default::default()
        }
        .validate(10, 10)
        .expect("bounded keyset should validate");
        let visible = sessions
            .sessions(&AuthPrincipal::User(other), page)
            .await
            .expect("a different principal should receive an empty page");
        assert!(visible.edges.is_empty());
    }

    let messages = sessions
        .messages(
            &principal,
            AiSessionId(session.id),
            KeysetConnectionInput {
                last: Some(10),
                ..Default::default()
            }
            .validate(10, 10)
            .expect("bounded keyset should validate"),
        )
        .await
        .expect("generated database keyset query should load the message");
    assert_eq!(messages.edges.len(), 1);
    assert_eq!(messages.edges[0].node.id, queued.message_id);

    let renamed = sessions
        .rename_session(
            &principal,
            RenameAiSessionInput {
                session_id: session.id,
                title: "Renamed database parity".to_owned(),
                client_mutation_id: Uuid::new_v4(),
                expected_title_revision: Some(0),
            },
        )
        .await
        .expect("owner rename should commit on database");
    assert_eq!(renamed.title_revision, 1);
    assert_eq!(renamed.title, "Renamed database parity");

    let default_session = sessions
        .create_session(
            &principal,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "durable-parity".to_owned(),
                    id: "scope-1".to_owned(),
                    tenant_id: Some("durable-parity-tenant".to_owned()),
                },
                title: None,
            },
        )
        .await
        .expect("default-title session should insert on database");
    let default_queued = sessions
        .send_message(
            &principal,
            SendAiMessageInput {
                session_id: default_session.id,
                text: "Generate a database-backed title".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("first database message should enqueue title work");
    let title_work = OrmAiSessionTitleWorkService::new(
        database.clone(),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(ParityPrincipalResolver {
            principal: principal.clone(),
            clock: clock.clone(),
        }),
        clock.clone(),
        AiSessionTitleWorkLimits::default(),
    );
    let title_claim = match title_work
        .claim_next("durable-title-worker")
        .await
        .expect("database title claim should succeed")
    {
        Some(claim) => claim,
        None => title_work
            .claim_next("durable-title-worker")
            .await
            .expect("database title claim retry should succeed")
            .expect("default-title work should remain after custom-title work is superseded"),
    };
    assert_eq!(title_claim.session_id(), AiSessionId(default_session.id));
    let title_input = title_work
        .open_first_message(&title_claim)
        .await
        .expect("current principal should open database first-message content");
    assert_eq!(title_input.text(), "Generate a database-backed title");
    let title_outcome = title_work
        .complete(&title_claim, "database title lifecycle".to_owned())
        .await
        .expect("database title completion should commit");
    let AiSessionTitleCommitOutcome::Applied(titled_session) = title_outcome else {
        panic!("default database title should remain eligible");
    };
    assert_eq!(titled_session.id, default_session.id);
    assert_eq!(titled_session.title, "database title lifecycle");
    assert_eq!(titled_session.title_revision, 1);

    let skills = OrmAiSkillCatalogService::new(
        database.clone(),
        Arc::new(AllowSkills),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: vec!["otp".to_owned()],
            allowed_acr: vec!["urn:durable-parity:loa:2".to_owned()],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
        clock.clone(),
    );
    let skill = skills
        .upsert_skill(
            &principal,
            UpsertAiSkillInput {
                id: None,
                scope: AiScopeInput {
                    kind: "durable-parity".to_owned(),
                    id: "scope-1".to_owned(),
                    tenant_id: Some("durable-parity-tenant".to_owned()),
                },
                name: "database parity skill".to_owned(),
                description: "Exercises generated exact-scope skill persistence.".to_owned(),
                expected_version: None,
            },
        )
        .await
        .expect("skill metadata should persist through generated database ORM APIs");
    let published_skill = skills
        .publish_version(
            &principal,
            PublishAiSkillVersionInput {
                skill_id: skill.id,
                expected_skill_version: skill.row_version,
                version: "1".to_owned(),
                instructions: "Use only freshly authorized tools.".to_owned(),
                allowed_tool_fingerprints: vec!["a".repeat(64)],
                maximum_classification: AiSkillClassificationInput::Internal,
                maximum_tool_maturity: AiSkillMaturityInput::ReadOnly,
                activation: AiSkillActivationInput::Manual,
                input_schema: async_graphql::Json(serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "additionalProperties": false
                })),
                output_schema: async_graphql::Json(serde_json::json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "type": "object",
                    "additionalProperties": false
                })),
                required_provider_capabilities: AiSkillProviderCapabilitiesInput::default(),
                budget: AiSkillBudgetInput {
                    maximum_steps: 2,
                    maximum_duration_seconds: 30,
                    maximum_output_tokens: 1_024,
                    maximum_cost_microunits: None,
                },
                allowed_proposal_types: vec![],
                allowed_ui_intents: vec![],
                enable: true,
            },
        )
        .await
        .expect("protected immutable skill version should persist on database");
    assert!(published_skill.enabled);
    assert_eq!(
        skills
            .resolve_enabled_skills(
                &principal,
                AiScope::new("durable-parity", "scope-1").with_tenant_id("durable-parity-tenant"),
            )
            .await
            .expect("exact-scope database skill query should resolve")
            .len(),
        1
    );

    let rule_scope =
        AiScope::new("durable-parity", "scope-1").with_tenant_id("durable-parity-tenant");
    let rules = OrmAiRulePolicyService::new(
        database.clone(),
        Arc::new(AllowRules),
        Arc::new(ExactRuleHierarchy),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: vec!["otp".to_owned()],
            allowed_acr: vec!["urn:durable-parity:loa:2".to_owned()],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
        clock.clone(),
        rule_deployment_limits(),
    );
    rules
        .set_policy(
            &principal,
            SetAiRulePolicyInput {
                scope: AiScopeInput {
                    kind: rule_scope.kind.clone(),
                    id: rule_scope.id.clone(),
                    tenant_id: rule_scope.tenant_id.clone(),
                },
                enabled: true,
                maximum_classification: AiRuleClassificationInput::Internal,
                maximum_tool_maturity: AiRuleToolMaturityInput::ReadOnly,
                approval_requirement: AiRuleApprovalRequirement::OneShotForAllApplicationTools,
                allowed_tool_fingerprints: Some(vec!["b".repeat(64)]),
                allowed_provider_kinds: Some(vec![AiProviderKindInput::Ollama]),
                allowed_provider_capabilities: Some(vec![AiRuleProviderCapability::Streaming]),
                allow_provider_retention: false,
                allow_byok: false,
                budget: AiRuleBudgetInput {
                    maximum_steps: Some(5),
                    maximum_duration_seconds: Some(120),
                    maximum_output_tokens: Some(1_024),
                    maximum_cost_microunits: Some(500_000),
                    maximum_provider_calls: Some(5),
                    maximum_tool_units: Some(2),
                    maximum_image_units: Some(0),
                    maximum_web_search_calls: Some(0),
                },
                expected_version: None,
            },
        )
        .await
        .expect("strict rule policy should persist through generated database ORM APIs");
    let resolved_rules = rules
        .resolve_for_run(&principal, rule_scope)
        .await
        .expect("exact database rule hierarchy should resolve");
    assert_eq!(
        resolved_rules.constraints().maximum_classification,
        DataClassification::Internal
    );
    assert_eq!(resolved_rules.constraints().budget.maximum_steps, Some(5));
    assert!(!resolved_rules.constraints().allow_byok);

    let runs = OrmAiRunService::new(
        database,
        clock,
        AiRunServiceLimits::new(Duration::seconds(30), Duration::minutes(5), 16, 2, 8)
            .expect("run limits should validate"),
    );
    let claimed = runs
        .claim_next("durable-parity-worker")
        .await
        .expect("generated database claim transaction should succeed")
        .expect("queued run should be claimable");
    assert!([queued.run_id, default_queued.run_id].contains(&claimed.run_id().0));
    let running = runs
        .start(&claimed)
        .await
        .expect("fenced database state transition should succeed");
    assert!(matches!(runs.start(&claimed).await, Err(AiError::Conflict)));
    assert_eq!(running.run_id(), claimed.run_id());

    let mut case_variant = owner.clone();
    case_variant.user_id = owner.user_id.to_uppercase();
    let case_variant = AuthPrincipal::User(case_variant);
    let other_session = sessions
        .create_session(
            &case_variant,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "durable-parity".to_owned(),
                    id: "scope-1".to_owned(),
                    tenant_id: Some("durable-parity-tenant".to_owned()),
                },
                title: Some("Case-distinct owner".to_owned()),
            },
        )
        .await
        .expect("the case-distinct owner should have a session");
    sessions
        .send_message(
            &case_variant,
            SendAiMessageInput {
                session_id: other_session.id,
                text: "Case-distinct inbox entry".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("case-distinct owners must coexist in the durable inbox");
    for (reader, visible, hidden) in [
        (&principal, session.id, other_session.id),
        (&case_variant, other_session.id, session.id),
    ] {
        assert!(
            sessions
                .session(reader, AiSessionId(visible))
                .await
                .expect("the owner's persisted session should be readable")
                .is_some()
        );
        assert!(
            sessions
                .session(reader, AiSessionId(hidden))
                .await
                .expect("an unauthorized session should be indistinguishable from a missing one")
                .is_none()
        );
    }
    #[cfg(feature = "_mssql")]
    assert!(matches!(
        sessions
            .sessions(
                &case_variant,
                KeysetConnectionInput {
                    first: Some(10),
                    ..Default::default()
                }
                .validate(10, 10)
                .expect("bounded keyset should validate"),
            )
            .await,
        Err(AiError::InvalidConfiguration(message)) if message.contains("runtime relation batches")
    ));

    drop(sessions);
    drop(skills);
    drop(rules);
    drop(runs);
    drop(container);
}

/// A 0.127.0 store with runs upgrades the recovery ledger and run epoch
/// columns in place, re-plans empty, and opens its first epoch.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_upgrades_a_prior_store_to_the_recovery_ledger() {
    let Some(container) = OwnedPostgres::start().expect("owned PostgreSQL should start") else {
        return;
    };
    let database = Database::<AiOrmBackend>::connect_postgres(container.connection_url())
        .await
        .expect("ORM should connect only to the owned container");
    let module = AiSchemaModule;
    let mut prior_entities = module
        .entities()
        .iter()
        .copied()
        .filter(|entity| {
            !matches!(
                entity.table_name,
                "graphql_orm_ai_runs" | "graphql_orm_ai_runtime_recovery"
            )
        })
        .collect::<Vec<_>>();
    prior_entities.push(LegacyAiRunRecord::metadata());
    prior_entities.push(LegacyAiRuntimeRecoveryRecord::metadata());
    let prior = database
        .schema()
        .plan_migration_to_entities("ai-recovery-prior-v1", "prior AI schema", &prior_entities)
        .await
        .expect("prior AI schema should plan");
    database
        .schema()
        .apply_migration(&prior, ApplyOptions::default())
        .await
        .expect("prior AI schema should apply");
    let principal = AuthPrincipal::from(
        AuthUser::new("upgrade-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    );
    let legacy_run = |id: Uuid, state: &str| CreateLegacyAiRunRecordInput {
        execution_selection: None,
        id,
        session_id: Uuid::new_v4(),
        input_message_id: Uuid::new_v4(),
        principal_reference: serde_json::to_value(principal.reference())
            .expect("principal reference should serialize"),
        state: state.to_owned(),
        attempt_id: None,
        lease_owner: None,
        lease_generation: 0,
        lease_expires_at: None,
        lease_heartbeat_at: None,
        retry_count: 0,
        next_attempt_at: None,
        error_code: None,
        latest_checkpoint_id: None,
        cancellation_request_id: None,
        cancellation_requested_at: None,
    };
    LegacyAiRunRecord::insert(&database, legacy_run(Uuid::new_v4(), "completed"))
        .await
        .expect("a prior-schema run should insert");

    let current = database
        .schema()
        .plan_migration_to_entities(
            "ai-recovery-current-v1",
            "current AI schema",
            module.entities(),
        )
        .await
        .expect("current AI schema should plan");
    database
        .schema()
        .apply_migration(&current, ApplyOptions::default())
        .await
        .expect("the recovery ledger and run epoch columns should migrate in place");
    let repeated = database
        .schema()
        .plan_migration_to_entities(
            "ai-recovery-current-v2",
            "current AI schema",
            module.entities(),
        )
        .await
        .expect("current AI schema should replan");
    assert!(
        repeated.steps.is_empty() && repeated.statements.is_empty(),
        "{:?}",
        repeated.statements
    );

    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(OffsetDateTime::now_utc()));
    let recovery = OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone());
    // The upgraded store already holds runs. The operator records that it
    // was upgraded in place, so nothing is closed.
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    let proof = recovery
        .acknowledge_in_place_upgrade("upgrade-operator", "upgraded 0.127.0 in place")
        .await
        .expect("an in-place upgrade should open the store");
    let fresh = Uuid::new_v4();
    LegacyAiRunRecord::insert(&database, legacy_run(fresh, "queued"))
        .await
        .expect("new work should insert");
    let runs = OrmAiRunService::new(
        database.clone(),
        clock,
        AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8)
            .expect("run limits"),
    );
    let lease = runs
        .claim_next("upgraded-worker")
        .await
        .expect("claim")
        .expect("new work should lease on the upgraded store");
    assert_eq!(lease.run_id().0, fresh);
    assert_eq!(lease.recovery_epoch_id(), Some(proof.epoch_id()));
}

/// Concurrent fenced terminal transitions of one owner's runs contend on the
/// owner's inbox stream row. Under SERIALIZABLE the losers see a retryable
/// serialization failure, which must be retried rather than reported as a
/// persistence failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn owned_database_retries_serialization_failures_in_concurrent_run_transitions() {
    let Some((container, database)) = owned_database().await else {
        return;
    };
    let migration = database
        .schema()
        .plan_migration_to_entities(
            "ai-postgres-concurrency-v1",
            "graphql-orm-ai concurrent transition parity",
            AiSchemaModule.entities(),
        )
        .await
        .expect("AI schema should plan for PostgreSQL");
    apply_parity_migration(&container, &database, &migration).await;
    graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
        database.clone(),
        std::sync::Arc::new(agql_auth::SystemClock),
    )
    .readiness_proof()
    .await
    .expect("a test store should record its first live epoch");
    let now = OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp())
        .expect("current whole-second test time should validate");
    let clock = Arc::new(FixedClock::new(now));
    let sessions = OrmAiSessionService::new(
        database.clone(),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    )
    .with_clock(clock.clone());
    let principal = principal(now);
    const RUNS: usize = 8;
    for index in 0..RUNS {
        let session = sessions
            .create_session(
                &principal,
                CreateAiSessionInput {
                    execution_selection: None,
                    scope: AiScopeInput {
                        kind: "postgres-parity".to_owned(),
                        id: "scope-1".to_owned(),
                        tenant_id: Some("durable-parity-tenant".to_owned()),
                    },
                    title: Some(format!("Concurrent transition {index}")),
                },
            )
            .await
            .expect("session should be inserted");
        sessions
            .send_message(
                &principal,
                SendAiMessageInput {
                    session_id: session.id,
                    text: "Synthetic concurrent transition".to_owned(),
                    attachment_ids: vec![],
                    client_message_id: Uuid::new_v4(),
                    references: Vec::new(),
                },
            )
            .await
            .expect("message should queue a run");
    }
    let runs = Arc::new(OrmAiRunService::new(
        database.clone(),
        clock,
        AiRunServiceLimits::new(Duration::seconds(60), Duration::minutes(5), 16, 2, 16)
            .expect("run limits should validate"),
    ));
    let mut leases = Vec::new();
    for _ in 0..RUNS {
        let claimed = runs
            .claim_next("postgres-concurrency-worker")
            .await
            .expect("claim should succeed")
            .expect("queued run should be claimable");
        leases.push(runs.start(&claimed).await.expect("run should start"));
    }
    let barrier = Arc::new(tokio::sync::Barrier::new(RUNS));
    let tasks = leases.into_iter().map(|lease| {
        let runs = Arc::clone(&runs);
        let barrier = Arc::clone(&barrier);
        tokio::spawn(async move {
            barrier.wait().await;
            runs.finish(
                &lease,
                AiRunCompletion::new(
                    AiRunState::Failed,
                    "provider_failed",
                    Some("provider_failed".to_owned()),
                    None,
                )
                .expect("completion should validate"),
            )
            .await
        })
    });
    for task in tasks.collect::<Vec<_>>() {
        task.await
            .expect("transition task should join")
            .expect("a serialization conflict must be retried, not surfaced");
    }
    drop(runs);
    drop(sessions);
    drop(container);
}

/// PostgreSQL row-level security that hides a run's session from the
/// recovery role must not make the run look corrupt: the run is skipped and
/// left as it is, never quarantined, and is recovered once the row is
/// readable again.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_row_security_hiding_a_session_skips_instead_of_quarantining() {
    let Some(container) = OwnedPostgres::start().expect("owned PostgreSQL should start") else {
        return;
    };
    let database = Database::<AiOrmBackend>::connect_postgres(container.connection_url())
        .await
        .expect("ORM should connect only to the owned container");
    let migration = database
        .schema()
        .plan_migration_to_entities(
            "ai-postgres-rls-recovery-v1",
            "graphql-orm-ai row security recovery parity",
            AiSchemaModule.entities(),
        )
        .await
        .expect("AI schema should plan for PostgreSQL");
    database
        .schema()
        .apply_migration(&migration, ApplyOptions::default())
        .await
        .expect("AI schema should apply to the owned PostgreSQL database");
    let paths = vec![
        "graphql_orm_ai_sessions".to_owned(),
        "__missing_security_probe".to_owned(),
        "graphql_orm_ai_sessions".to_owned(),
    ];
    let states =
        <AiOrmBackend as graphql_orm::graphql::orm::RlsIntrospectionBackend>::probe_row_security(
            database.pool(),
            &paths,
        )
        .await
        .unwrap();
    assert_eq!(states, vec![Some(false), None, Some(false)]);
    graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
        database.clone(),
        std::sync::Arc::new(agql_auth::SystemClock),
    )
    .readiness_proof()
    .await
    .expect("a test store should record its first live epoch");
    let now = OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp())
        .expect("current whole-second test time should validate");
    let clock = Arc::new(FixedClock::new(now));
    let sessions = OrmAiSessionService::new(
        database.clone(),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    )
    .with_clock(clock.clone());
    let principal = principal(now);
    let session = sessions
        .create_session(
            &principal,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "postgres-parity".to_owned(),
                    id: "scope-1".to_owned(),
                    tenant_id: Some("durable-parity-tenant".to_owned()),
                },
                title: Some("Row security recovery".to_owned()),
            },
        )
        .await
        .expect("session should be inserted");
    sessions
        .send_message(
            &principal,
            SendAiMessageInput {
                session_id: session.id,
                text: "Synthetic row security recovery".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("message should queue a run");
    let limits = AiRunServiceLimits::new(Duration::seconds(60), Duration::minutes(5), 16, 2, 8)
        .expect("run limits should validate");
    let owner_runs = OrmAiRunService::new(database.clone(), clock.clone(), limits);
    let claimed = owner_runs
        .claim_next("postgres-rls-worker")
        .await
        .expect("claim should succeed")
        .expect("queued run should be claimable");
    owner_runs.start(&claimed).await.expect("run should start");
    let run_id = claimed.run_id().0;
    let pool = database.pool();
    for statement in [
        "UPDATE graphql_orm_ai_runs SET lease_expires_at = 0".to_owned(),
        "CREATE ROLE ai_recovery_role LOGIN PASSWORD 'ai_recovery_password' NOSUPERUSER NOBYPASSRLS".to_owned(),
        "GRANT USAGE ON SCHEMA public TO ai_recovery_role".to_owned(),
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ai_recovery_role"
            .to_owned(),
        "CREATE SCHEMA ai_operator_shadow AUTHORIZATION ai_recovery_role".to_owned(),
        "CREATE FUNCTION ai_operator_shadow.false_oid(oid, oid) RETURNS boolean LANGUAGE SQL IMMUTABLE AS 'SELECT false'".to_owned(),
        "CREATE FUNCTION ai_operator_shadow.false_char(\"char\", \"char\") RETURNS boolean LANGUAGE SQL IMMUTABLE AS 'SELECT false'".to_owned(),
        "CREATE OPERATOR ai_operator_shadow.= (FUNCTION = ai_operator_shadow.false_oid, LEFTARG = oid, RIGHTARG = oid)".to_owned(),
        "CREATE OPERATOR ai_operator_shadow.= (FUNCTION = ai_operator_shadow.false_char, LEFTARG = \"char\", RIGHTARG = \"char\")".to_owned(),
        "ALTER ROLE ai_recovery_role SET search_path = ai_operator_shadow, pg_catalog, public".to_owned(),
        "ALTER TABLE graphql_orm_ai_sessions ENABLE ROW LEVEL SECURITY".to_owned(),
        "CREATE POLICY hide_every_session ON graphql_orm_ai_sessions USING (false)".to_owned(),
    ] {
        graphql_orm::sqlx::query(&statement)
            .execute(pool)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    let role_url = container.connection_url().replacen(
        &format!("{}:{}@", container.user, container.password),
        "ai_recovery_role:ai_recovery_password@",
        1,
    );
    let role_database = Database::<AiOrmBackend>::connect_postgres(role_url)
        .await
        .expect("the recovery role should connect");
    let shadowed: bool =
        graphql_orm::sqlx::query_scalar("SELECT 1::pg_catalog.oid = 1::pg_catalog.oid")
            .fetch_one(role_database.pool())
            .await
            .unwrap();
    assert!(
        !shadowed,
        "the hostile operator really is first on this role's search path"
    );
    let states =
        <AiOrmBackend as graphql_orm::graphql::orm::RlsIntrospectionBackend>::probe_row_security(
            role_database.pool(),
            &paths,
        )
        .await
        .unwrap();
    assert_eq!(
        states,
        vec![Some(true), None, Some(true)],
        "probe must use catalog operators despite search_path shadowing"
    );
    let role_runs = OrmAiRunService::new(role_database.clone(), clock, limits);
    for _ in 0..2 {
        let report = role_runs
            .recover_expired_leases()
            .await
            .expect("a hidden session must not fail the pass");
        assert_eq!(report.skipped, 1, "{report:?}");
        assert_eq!(report.quarantined, 0, "{report:?}");
        let run = graphql_orm::sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT state, error_code FROM graphql_orm_ai_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("run should read");
        assert_eq!(run, ("running".to_owned(), None));
    }
    graphql_orm::sqlx::query("ALTER TABLE graphql_orm_ai_sessions DISABLE ROW LEVEL SECURITY")
        .execute(pool)
        .await
        .expect("row security should disable");
    let report = role_runs
        .recover_expired_leases()
        .await
        .expect("recovery should succeed once the session is readable");
    assert_eq!(report.recovery_required, 1, "{report:?}");
    assert_eq!(report.quarantined, 0, "{report:?}");
    drop(role_runs);
    drop(role_database);
    drop(owner_runs);
    drop(sessions);
    drop(database);
    drop(container);
}

/// Host anchor storage for the epoch-anchor parity test.
#[derive(Default)]
struct ParityEpochAnchor(
    std::sync::Mutex<Option<AiRuntimeEpochAnchor>>,
    Arc<tokio::sync::Mutex<()>>,
);

#[async_trait]
impl AiRuntimeEpochAnchorStore for ParityEpochAnchor {
    async fn load(&self) -> Result<Option<AiRuntimeEpochAnchor>, AiError> {
        Ok(self.0.lock().expect("anchor").clone())
    }

    async fn lock_rotation(&self) -> Result<Box<dyn Send>, AiError> {
        Ok(Box::new(self.1.clone().lock_owned().await))
    }
    async fn compare_exchange(
        &self,
        expected: Option<&AiRuntimeEpochAnchor>,
        anchor: &AiRuntimeEpochAnchor,
    ) -> Result<bool, AiError> {
        tokio::task::yield_now().await;
        let mut value = self.0.lock().expect("anchor");
        if value.as_ref() != expected {
            return Ok(false);
        }
        *value = Some(anchor.clone());
        Ok(true)
    }
}

/// The host-held epoch anchor rotates in the live epoch's JSON value on
/// PostgreSQL exactly as on SQLite: an ordinary restart keeps its epoch, and
/// a store whose generation the host does not hold stays closed until an
/// operator reconciles and acknowledges.
#[tokio::test]
async fn owned_database_epoch_anchor_rotates_and_refuses_a_generation_it_does_not_hold() {
    let Some((container, database)) = owned_database().await else {
        return;
    };
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-epoch-anchor-v1",
            "graphql-orm-ai epoch anchor parity",
            module.entities(),
        )
        .await
        .expect("AI schema should plan");
    apply_parity_migration(&container, &database, &plan).await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(OffsetDateTime::now_utc()));
    let anchor = Arc::new(ParityEpochAnchor::default());
    let recovery = OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone())
        .with_epoch_anchor(anchor.clone());

    #[cfg(feature = "_mssql")]
    {
        let restore = database
            .begin_restore("owned-ai-restore", StdDuration::from_secs(1))
            .await
            .expect("host should take the SQL Server restore lock");
        assert!(recovery.readiness_proof().await.is_err());
        restore
            .finish()
            .await
            .expect("host should finish physical restore");

        let retention = OrmAiSessionRetentionService::new(
            database.clone(),
            clock.clone(),
            AiSessionRetentionLimits::default(),
        );
        assert!(matches!(
            retention.prune_session_content(None).await,
            Err(AiError::InvalidConfiguration(message)) if message.contains("checkpoint purge")
        ));
    }

    let first = recovery.readiness_proof().await.expect("first open");
    let parallel = OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone())
        .with_epoch_anchor(anchor.clone());
    let (a, b) = tokio::join!(recovery.readiness_proof(), parallel.readiness_proof());
    assert_eq!(
        a.expect("rotation a").epoch_id(),
        b.expect("rotation b").epoch_id()
    );
    let image_anchor = anchor.0.lock().expect("anchor").clone().expect("anchor");
    let second = recovery.readiness_proof().await.expect("ordinary restart");
    assert_eq!(second.epoch_id(), first.epoch_id());
    let current_anchor = anchor.0.lock().expect("anchor").clone().expect("anchor");
    assert_ne!(current_anchor.generation(), image_anchor.generation());
    assert_eq!(current_anchor.pending_generation(), None);

    // The store and the host anchor disagree by one rotation, as they do
    // after a physical restore of an earlier image.
    let stale = Arc::new(ParityEpochAnchor(
        std::sync::Mutex::new(Some(image_anchor)),
        Arc::default(),
    ));
    let mismatched = OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone())
        .with_epoch_anchor(stale.clone());
    assert!(matches!(
        mismatched.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
    // The refusal wrote nothing: the matching anchor still opens the store.
    assert_eq!(
        recovery
            .readiness_proof()
            .await
            .expect("the matching anchor still opens")
            .epoch_id(),
        first.epoch_id()
    );

    // Reconcile and acknowledge re-establish the anchor on a new epoch.
    let applied = mismatched
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(database.clone()),
            "epoch-anchor-parity",
            Some("restore-operator".to_owned()),
        )
        .await
        .expect("closure should apply");
    let acknowledged = mismatched
        .acknowledge_reviewed_restore(applied.epoch_id(), "restore-operator", "reviewed")
        .await
        .expect("acknowledged restore");
    assert_ne!(acknowledged.epoch_id(), first.epoch_id());
    assert_eq!(
        mismatched
            .readiness_proof()
            .await
            .expect("the acknowledged store reopens")
            .epoch_id(),
        acknowledged.epoch_id()
    );
}

/// Parity anchor storage that can hold one finalizing write (one that clears
/// the pending generation), which an open makes after its database commit.
#[derive(Default)]
struct GatedParityAnchor {
    value: std::sync::Mutex<Option<AiRuntimeEpochAnchor>>,
    rotation: Arc<tokio::sync::Mutex<()>>,
    lease_requested: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<bool>>>,
    gate: std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

impl GatedParityAnchor {
    fn held(&self) -> AiRuntimeEpochAnchor {
        self.value
            .lock()
            .expect("anchor")
            .clone()
            .expect("an anchor should be stored")
    }
}

#[async_trait]
impl AiRuntimeEpochAnchorStore for GatedParityAnchor {
    async fn load(&self) -> Result<Option<AiRuntimeEpochAnchor>, AiError> {
        Ok(self.value.lock().expect("anchor").clone())
    }

    async fn lock_rotation(&self) -> Result<Box<dyn Send>, AiError> {
        if let Some(requested) = self.lease_requested.lock().expect("lease signal").take() {
            let _ = requested.send(self.rotation.try_lock().is_err());
        }
        Ok(Box::new(self.rotation.clone().lock_owned().await))
    }

    async fn compare_exchange(
        &self,
        expected: Option<&AiRuntimeEpochAnchor>,
        anchor: &AiRuntimeEpochAnchor,
    ) -> Result<bool, AiError> {
        if anchor.pending_generation().is_none() {
            let gate = self.gate.lock().expect("gate").take();
            if let Some((reached, release)) = gate {
                let _ = reached.send(());
                let _ = release.await;
            }
        }
        let mut value = self.value.lock().expect("anchor");
        if value.as_ref() != expected {
            return Ok(false);
        }
        *value = Some(anchor.clone());
        Ok(true)
    }
}

/// Racer A commits its generation on PostgreSQL and is then held before its
/// final anchor write while racer B attempts a full rotation. The rotation
/// lease makes B wait for A, so the anchor ends on B's generation and a fresh
/// open succeeds. Without the lease, A's late write strands the store.
#[tokio::test]
async fn owned_database_rotation_held_after_commit_cannot_strand_a_later_rotation() {
    let Some((container, database)) = owned_database().await else {
        return;
    };
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-epoch-anchor-race-v1",
            "graphql-orm-ai epoch anchor race parity",
            AiSchemaModule.entities(),
        )
        .await
        .expect("AI schema should plan");
    apply_parity_migration(&container, &database, &plan).await;
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new(OffsetDateTime::now_utc()));
    let anchor = Arc::new(GatedParityAnchor::default());
    let recovery = |anchor: &Arc<GatedParityAnchor>| {
        OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone())
            .with_epoch_anchor(anchor.clone())
    };
    let epoch = recovery(&anchor)
        .readiness_proof()
        .await
        .expect("first open")
        .epoch_id();

    let (reached_signal, reached) = tokio::sync::oneshot::channel();
    let (release, release_signal) = tokio::sync::oneshot::channel();
    *anchor.gate.lock().expect("gate") = Some((reached_signal, release_signal));
    let racer_a = tokio::spawn({
        let recovery = recovery(&anchor);
        async move { recovery.readiness_proof().await }
    });
    let deadline = tokio::time::Instant::now() + StdDuration::from_secs(30);
    tokio::time::timeout_at(deadline, reached)
        .await
        .expect("racer A should reach the final anchor write before the deadline")
        .expect("racer A commits and reaches its final anchor write");
    let committed_by_a = anchor
        .held()
        .pending_generation()
        .map(str::to_owned)
        .expect("racer A staged its generation");

    let (lease_requested, lease_request) = tokio::sync::oneshot::channel();
    *anchor.lease_requested.lock().expect("lease signal") = Some(lease_requested);
    let recovery_b = recovery(&anchor);
    let racer_b = recovery_b.readiness_proof();
    tokio::pin!(racer_b);

    // Let B run until it either finishes a whole rotation or waits on the
    // lease racer A still holds.
    let early_b = tokio::time::timeout_at(deadline, async {
        tokio::select! {
            biased;
            result = &mut racer_b => Some(result),
            request = lease_request => {
                if request.expect("racer B signals whether the lease is contended") {
                    None
                } else {
                    Some(racer_b.as_mut().await)
                }
            }
        }
    })
    .await
    .expect("racer B should request the lease or finish before the deadline");

    let b_rotated_while_a_was_held = early_b.is_some();
    release.send(()).expect("racer A is still held");
    let (a, b) = tokio::time::timeout_at(deadline, async {
        tokio::join!(racer_a, async {
            match early_b {
                Some(result) => result,
                None => racer_b.await,
            }
        })
    })
    .await
    .expect("both racers should finish before the deadline");
    let a = a.expect("racer A task");
    assert!(
        matches!(a, Ok(_) | Err(AiError::Conflict)),
        "racer A either finishes or refuses cleanly: {a:?}"
    );
    assert_eq!(b.expect("racer B rotates").epoch_id(), epoch);
    assert_ne!(
        anchor.held().generation(),
        Some(committed_by_a.as_str()),
        "racer A's late write replaced racer B's anchor \
         (B rotated while A was held: {b_rotated_while_a_was_held})"
    );
    assert_eq!(anchor.held().pending_generation(), None);
    assert_eq!(
        tokio::time::timeout_at(deadline, recovery(&anchor).readiness_proof())
            .await
            .expect("the fresh open should finish before the deadline")
            .expect("a fresh open succeeds after both rotations")
            .epoch_id(),
        epoch
    );
    drop(database);
    drop(container);
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_broker_v2_entity_capability_executes_one_root_through_the_generated_schema()
{
    let Some(container) = OwnedPostgres::start().expect("owned PostgreSQL should start") else {
        return;
    };
    let database = Database::<AiOrmBackend>::connect_postgres(container.connection_url())
        .await
        .expect("ORM should connect only to the owned container");
    broker_entity_parity::entity_capability_round_trip(database).await;
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_broker_v3_pages_a_keyset_root_through_continuation_handles() {
    let Some(container) = OwnedPostgres::start().expect("owned PostgreSQL should start") else {
        return;
    };
    let database = Database::<AiOrmBackend>::connect_postgres(container.connection_url())
        .await
        .expect("ORM should connect only to the owned container");
    broker_entity_parity::keyset_continuation_round_trip(database).await;
}

#[path = "../support/legacy_approval_upgrade.rs"]
mod legacy_approval_upgrade;

#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_upgrades_legacy_approval_lookup_index() {
    let Some((_server, database)) = owned_database().await else {
        return;
    };
    legacy_approval_upgrade::legacy_approval_upgrade(&database).await;
}

#[cfg(feature = "_mssql")]
#[tokio::test]
async fn owned_mssql_upgrades_legacy_approval_lookup_index() {
    let Some((_server, database)) = owned_database().await else {
        return;
    };
    legacy_approval_upgrade::legacy_approval_upgrade(&database).await;
}

fn simulated_backup_identity(version: &'static str) -> AiBackupSchemaModuleIdentity {
    use graphql_orm::graphql::orm::{
        SchemaModuleDescriptor, backup_descriptors_from_entities, stable_schema_module_fingerprint,
    };
    let module = AiSchemaModule;
    let descriptor = SchemaModuleDescriptor::new(AI_SCHEMA_MODULE_ID, version, AI_TABLE_NAMESPACE);
    let fingerprint = stable_schema_module_fingerprint(
        &descriptor,
        &backup_descriptors_from_entities(module.entities()),
        module.restore_hooks(),
    );
    AiBackupSchemaModuleIdentity::new(AI_SCHEMA_MODULE_ID, version, fingerprint)
        .expect("simulated backup identity should validate")
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn owned_postgres_backup_restore_preflight_enforces_module_identity_before_import() {
    use graphql_orm::graphql::orm::{GraphqlOrmBackupRuntime, RestoreContext};
    use std::collections::BTreeMap;

    let Some((source_server, source_db)) = owned_database().await else {
        return;
    };
    let Some((target_server, target_db)) = owned_database().await else {
        return;
    };

    let module = AiSchemaModule;
    let entities = module.entities().to_vec();
    for (server, db) in [(&source_server, &source_db), (&target_server, &target_db)] {
        let migration = db
            .schema()
            .plan_migration_to_entities("ai-pg-backup-preflight-v1", "AI module", &entities)
            .await
            .expect("plan AI migration on PostgreSQL");
        apply_parity_migration(server, db, &migration).await;
    }

    let clock = Arc::new(SystemClock);
    OrmAiRuntimeRecoveryService::new(source_db.clone(), clock.clone())
        .readiness_proof()
        .await
        .expect("source records initial live epoch");
    let session_id = Uuid::new_v4();
    PostgresRestoreAttachmentSessionSeed::insert(
        &source_db,
        CreatePostgresRestoreAttachmentSessionSeedInput {
            id: session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "pg-preflight-owner".to_owned(),
            tenant_id: Some("tenant-1".to_owned()),
            scope_kind: "project".to_owned(),
            scope_id: "proj-pg".to_owned(),
            title: "postgres preflight session".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: 1_900_000_000,
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("seed source session");

    let backup_schema = source_db.schema_snapshot("ai-pg-backup-preflight-v1", &entities);
    let mut descriptors = source_db.list_backup_entities(&entities);
    descriptors.sort_by_key(|d| (d.export_order, d.table_name.clone()));
    let mut snapshot = source_db
        .begin_consistent_snapshot()
        .await
        .expect("begin PostgreSQL backup snapshot");
    let mut exported_rows = BTreeMap::new();
    for descriptor in &descriptors {
        let rows = source_db
            .export_table_rows(&mut snapshot, descriptor)
            .await
            .expect("export PostgreSQL table rows");
        exported_rows.insert(descriptor.table_name.clone(), rows);
    }
    drop(snapshot);

    let target_schema = target_db.schema_snapshot("ai-pg-backup-preflight-v1", &entities);
    let assert_target_empty = || async {
        for entity in &entities {
            let sql = format!("SELECT COUNT(*) FROM \"{}\"", entity.table_name);
            let count: (i64,) = graphql_orm::sqlx::query_as(&sql)
                .fetch_one(target_db.pool())
                .await
                .expect("count target PostgreSQL rows");
            assert_eq!(
                count.0, 0,
                "refused PostgreSQL restore must leave {} untouched",
                entity.table_name
            );
        }
    };
    let clear_target = || async {
        let tables = entities
            .iter()
            .map(|entity| format!("\"{}\"", entity.table_name))
            .collect::<Vec<_>>()
            .join(", ");
        graphql_orm::sqlx::query(&format!("TRUNCATE TABLE {tables} CASCADE"))
            .execute(target_db.pool())
            .await
            .expect("truncate target AI tables");
    };

    // 1. Newer-module backup is refused BEFORE import with zero rows written.
    let older_running = simulated_backup_identity("0.84.0");
    let older_preflight =
        AiBackupRestorePreflight::for_module(older_running).expect("older preflight");
    let mut current_meta = BTreeMap::new();
    AiBackupSchemaModuleIdentity::write_current_to_metadata(&mut current_meta)
        .expect("record current module identity");
    let err = older_preflight
        .restore_backup_rows(
            &target_db,
            &current_meta,
            &backup_schema,
            &target_schema,
            &mut exported_rows.clone(),
            &RestoreContext::empty_database(),
        )
        .await
        .expect_err("older build must refuse newer-module PostgreSQL backup");
    assert!(matches!(
        err,
        AiBackupRestoreError::Preflight(AiBackupRestorePreflightError::NewerSchemaModule { .. })
    ));
    assert_target_empty().await;

    // 2. Malformed identity is refused BEFORE import with zero rows written.
    let current_preflight =
        AiBackupRestorePreflight::for_current_module().expect("current preflight");
    let bad_meta = BTreeMap::from([(
        AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY.to_owned(),
        "{malformed".to_owned(),
    )]);
    let err = current_preflight
        .restore_backup_rows(
            &target_db,
            &bad_meta,
            &backup_schema,
            &target_schema,
            &mut exported_rows.clone(),
            &RestoreContext::empty_database(),
        )
        .await
        .expect_err("malformed identity must be refused on PostgreSQL");
    assert!(matches!(
        err,
        AiBackupRestoreError::Preflight(
            AiBackupRestorePreflightError::MalformedModuleIdentity { .. }
        )
    ));
    assert_target_empty().await;

    // 2b. Strict require_identity(true) refuses pre-identity backup with zero rows written.
    let strict_preflight = current_preflight.clone().require_identity(true);
    let err = strict_preflight
        .restore_backup_rows(
            &target_db,
            &BTreeMap::new(),
            &backup_schema,
            &target_schema,
            &mut exported_rows.clone(),
            &RestoreContext::empty_database(),
        )
        .await
        .expect_err("strict preflight must refuse backup without identity on PostgreSQL");
    assert!(matches!(
        err,
        AiBackupRestoreError::Preflight(
            AiBackupRestorePreflightError::MissingModuleIdentity { .. }
        )
    ));
    assert_target_empty().await;

    // 3. Older-module backup takes the reviewed-mismatch path.
    let older_backup = simulated_backup_identity("0.84.0");
    let mut older_meta = BTreeMap::new();
    older_backup
        .write_to_metadata(&mut older_meta)
        .expect("write older metadata");
    let decision = current_preflight
        .restore_backup_rows(
            &target_db,
            &older_meta,
            &backup_schema,
            &target_schema,
            &mut exported_rows.clone(),
            &RestoreContext::empty_database(),
        )
        .await
        .expect("older-module PostgreSQL backup restores");
    assert!(matches!(
        decision,
        AiBackupRestorePreflightDecision::OlderModule { .. }
    ));
    assert!(
        PostgresRestoreAttachmentSessionSeed::find_by_id(&target_db, &session_id)
            .await
            .expect("query restored session")
            .is_some()
    );
    let recovery = OrmAiRuntimeRecoveryService::new(target_db.clone(), clock.clone());
    let applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(target_db.clone()),
            decision
                .snapshot_module_fingerprint()
                .expect("older fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile older PostgreSQL restore");
    assert!(applied.plan().plan().issues.iter().any(|issue| {
        issue.severity == AiRestoreIssueSeverity::Fatal
            && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
    }));
    recovery
        .acknowledge_reviewed_restore(applied.epoch_id(), "operator", "reviewed older restore")
        .await
        .expect("acknowledge older PostgreSQL restore");

    // 4. Same-version backup restores normally without fingerprint mismatch.
    clear_target().await;
    let decision = current_preflight
        .restore_backup_rows(
            &target_db,
            &current_meta,
            &backup_schema,
            &target_schema,
            &mut exported_rows.clone(),
            &RestoreContext::empty_database(),
        )
        .await
        .expect("same-version PostgreSQL backup restores");
    assert!(matches!(
        decision,
        AiBackupRestorePreflightDecision::ExactMatch { .. }
    ));
    let same_applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(target_db.clone()),
            decision
                .snapshot_module_fingerprint()
                .expect("current fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile same-version PostgreSQL restore");
    assert!(
        !same_applied
            .plan()
            .plan()
            .issues
            .iter()
            .any(|issue| issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH")
    );
    recovery
        .acknowledge_reviewed_restore(same_applied.epoch_id(), "operator", "reviewed same restore")
        .await
        .expect("acknowledge same-version PostgreSQL restore");

    // 4b. Same-version fingerprint mismatch routes to the existing reviewed-mismatch path.
    clear_target().await;
    let divergent_same_version = AiBackupSchemaModuleIdentity::new(
        AI_SCHEMA_MODULE_ID,
        AI_SCHEMA_MODULE_VERSION,
        "0000000000000000",
    )
    .expect("valid divergent same-version identity");
    let mut divergent_meta = BTreeMap::new();
    divergent_same_version
        .write_to_metadata(&mut divergent_meta)
        .expect("write divergent same-version metadata");
    let decision = current_preflight
        .restore_backup_rows(
            &target_db,
            &divergent_meta,
            &backup_schema,
            &target_schema,
            &mut exported_rows.clone(),
            &RestoreContext::empty_database(),
        )
        .await
        .expect("same-version fingerprint mismatch routes to reviewed path on PostgreSQL");
    assert!(matches!(
        decision,
        AiBackupRestorePreflightDecision::SameVersionFingerprintMismatch { .. }
    ));
    let divergent_applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(target_db.clone()),
            decision
                .snapshot_module_fingerprint()
                .expect("divergent backup fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile same-version fingerprint mismatch on PostgreSQL");
    assert!(divergent_applied.plan().plan().issues.iter().any(|issue| {
        issue.severity == AiRestoreIssueSeverity::Fatal
            && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
    }));
    recovery
        .acknowledge_reviewed_restore(
            divergent_applied.epoch_id(),
            "operator",
            "reviewed same-version fingerprint mismatch",
        )
        .await
        .expect("acknowledge same-version fingerprint mismatch on PostgreSQL");

    // 5. Backup with no identity takes the existing path.
    clear_target().await;
    let decision = current_preflight
        .restore_backup_rows(
            &target_db,
            &BTreeMap::new(),
            &backup_schema,
            &target_schema,
            &mut exported_rows.clone(),
            &RestoreContext::empty_database(),
        )
        .await
        .expect("legacy PostgreSQL backup without identity restores");
    assert_eq!(
        decision,
        AiBackupRestorePreflightDecision::LegacyWithoutIdentity
    );
    let legacy_applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(target_db.clone()),
            AiBackupSchemaModuleIdentity::current()
                .expect("current identity")
                .fingerprint,
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile legacy PostgreSQL restore");
    recovery
        .acknowledge_reviewed_restore(
            legacy_applied.epoch_id(),
            "operator",
            "reviewed legacy restore",
        )
        .await
        .expect("acknowledge legacy PostgreSQL restore");

    drop(target_db);
    drop(target_server);
    drop(source_db);
    drop(source_server);
}

#[cfg(feature = "_mssql")]
#[tokio::test]
async fn owned_mssql_backup_restore_preflight_enforces_module_identity_before_import() {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    let Some((server, database)) = owned_database().await else {
        return;
    };

    let module = AiSchemaModule;
    let migration = database
        .schema()
        .plan_migration_to_entities(
            "ai-mssql-backup-preflight-v1",
            "AI module",
            module.entities(),
        )
        .await
        .expect("plan AI migration on SQL Server");
    apply_parity_migration(&server, &database, &migration).await;

    let clock = Arc::new(SystemClock);
    let current_identity =
        AiBackupSchemaModuleIdentity::current().expect("current MSSQL AI module identity");
    let mut current_meta = BTreeMap::new();
    current_identity
        .write_to_metadata(&mut current_meta)
        .expect("write current metadata");

    // SQL Server does not implement `GraphqlOrmBackupRuntime::restore_backup_rows`;
    // hosts wire their SQL Server restore stage through `guard_import`, simulated
    // here by a seeded session insert so we prove preflight blocks writes before
    // the callback runs and preserves reconciliation after admitted writes.
    let insert_session = |session_id: Uuid| {
        let db = database.clone();
        async move {
            PostgresRestoreAttachmentSessionSeed::insert(
                &db,
                CreatePostgresRestoreAttachmentSessionSeedInput {
                    id: session_id,
                    owner_principal_kind: "user".to_owned(),
                    owner_subject: "mssql-preflight-owner".to_owned(),
                    tenant_id: Some("tenant-1".to_owned()),
                    scope_kind: "project".to_owned(),
                    scope_id: "proj-mssql".to_owned(),
                    title: "mssql preflight session".to_owned(),
                    state: "active".to_owned(),
                    stream_head: 0,
                    message_head: 0,
                    last_activity_at: 1_900_000_000,
                    archived_at: None,
                    deleted_at: None,
                },
            )
            .await
        }
    };
    let session_count = || async {
        PostgresRestoreAttachmentSessionSeed::query(database.pool())
            .count()
            .await
            .expect("count sessions on SQL Server")
    };

    // 1. Newer-module backup is refused BEFORE import; callback never runs and table stays empty.
    let older_running = simulated_backup_identity("0.84.0");
    let older_preflight =
        AiBackupRestorePreflight::for_module(older_running).expect("older preflight");
    let ran = Arc::new(AtomicBool::new(false));
    let ran_clone = Arc::clone(&ran);
    let err = older_preflight
        .guard_import(&current_meta, |_| async move {
            ran_clone.store(true, Ordering::SeqCst);
            insert_session(Uuid::new_v4()).await
        })
        .await
        .expect_err("older build must refuse newer-module backup on SQL Server");
    assert!(matches!(
        err,
        AiGuardedRestoreError::Preflight(AiBackupRestorePreflightError::NewerSchemaModule { .. })
    ));
    assert!(!ran.load(Ordering::SeqCst), "import callback must not run");
    assert_eq!(session_count().await, 0, "target table must remain empty");

    // 2. Malformed identity is refused BEFORE import; callback never runs and table stays empty.
    let current_preflight =
        AiBackupRestorePreflight::for_current_module().expect("current preflight");
    let bad_meta = BTreeMap::from([(
        AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY.to_owned(),
        r#"{"formatVersion":99}"#.to_owned(),
    )]);
    let ran_bad = Arc::new(AtomicBool::new(false));
    let ran_bad_clone = Arc::clone(&ran_bad);
    let err = current_preflight
        .guard_import(&bad_meta, |_| async move {
            ran_bad_clone.store(true, Ordering::SeqCst);
            insert_session(Uuid::new_v4()).await
        })
        .await
        .expect_err("malformed identity must be refused on SQL Server");
    assert!(matches!(
        err,
        AiGuardedRestoreError::Preflight(
            AiBackupRestorePreflightError::MalformedModuleIdentity { .. }
        )
    ));
    assert!(!ran_bad.load(Ordering::SeqCst));
    assert_eq!(session_count().await, 0);

    // 2b. Strict require_identity(true) refuses pre-identity backup before import.
    let strict_preflight = current_preflight.clone().require_identity(true);
    let ran_strict = Arc::new(AtomicBool::new(false));
    let ran_strict_clone = Arc::clone(&ran_strict);
    let err = strict_preflight
        .guard_import(&BTreeMap::new(), |_| async move {
            ran_strict_clone.store(true, Ordering::SeqCst);
            insert_session(Uuid::new_v4()).await
        })
        .await
        .expect_err("strict preflight must refuse backup without identity on SQL Server");
    assert!(matches!(
        err,
        AiGuardedRestoreError::Preflight(
            AiBackupRestorePreflightError::MissingModuleIdentity { .. }
        )
    ));
    assert!(!ran_strict.load(Ordering::SeqCst));
    assert_eq!(session_count().await, 0);

    // 3. Older-module backup takes the reviewed-mismatch path.
    let older_backup = simulated_backup_identity("0.84.0");
    let mut older_meta = BTreeMap::new();
    older_backup
        .write_to_metadata(&mut older_meta)
        .expect("write older metadata");
    let older_session_id = Uuid::new_v4();
    let (decision, _) = current_preflight
        .guard_import(&older_meta, |_| insert_session(older_session_id))
        .await
        .expect("older-module backup admitted on SQL Server");
    assert!(matches!(
        decision,
        AiBackupRestorePreflightDecision::OlderModule { .. }
    ));
    assert_eq!(session_count().await, 1);
    let recovery = OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone());
    let applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(database.clone()),
            decision
                .snapshot_module_fingerprint()
                .expect("older fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile older SQL Server restore");
    assert!(applied.plan().plan().issues.iter().any(|issue| {
        issue.severity == AiRestoreIssueSeverity::Fatal
            && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
    }));
    recovery
        .acknowledge_reviewed_restore(applied.epoch_id(), "operator", "reviewed older restore")
        .await
        .expect("acknowledge older SQL Server restore");

    // 4. Same-version backup restores normally without fingerprint mismatch.
    durable_database::execute_sql_server_batch(
        &server,
        "DELETE FROM [graphql_orm_ai_sessions]; DELETE FROM [graphql_orm_ai_runtime_recovery];",
    )
    .await
    .expect("reset SQL Server target tables");
    let same_session_id = Uuid::new_v4();
    let (decision, _) = current_preflight
        .guard_import(&current_meta, |_| insert_session(same_session_id))
        .await
        .expect("same-version backup admitted on SQL Server");
    assert!(matches!(
        decision,
        AiBackupRestorePreflightDecision::ExactMatch { .. }
    ));
    let same_applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(database.clone()),
            decision
                .snapshot_module_fingerprint()
                .expect("current fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile same-version SQL Server restore");
    assert!(
        !same_applied
            .plan()
            .plan()
            .issues
            .iter()
            .any(|issue| issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH")
    );
    recovery
        .acknowledge_reviewed_restore(same_applied.epoch_id(), "operator", "reviewed same restore")
        .await
        .expect("acknowledge same-version SQL Server restore");

    // 4b. Same-version fingerprint mismatch routes to the existing reviewed-mismatch path.
    durable_database::execute_sql_server_batch(
        &server,
        "DELETE FROM [graphql_orm_ai_sessions]; DELETE FROM [graphql_orm_ai_runtime_recovery];",
    )
    .await
    .expect("reset SQL Server target tables for same-version mismatch case");
    let divergent_same_version = AiBackupSchemaModuleIdentity::new(
        AI_SCHEMA_MODULE_ID,
        AI_SCHEMA_MODULE_VERSION,
        "0000000000000000",
    )
    .expect("valid divergent same-version identity");
    let mut divergent_meta = BTreeMap::new();
    divergent_same_version
        .write_to_metadata(&mut divergent_meta)
        .expect("write divergent same-version metadata");
    let divergent_session_id = Uuid::new_v4();
    let (decision, _) = current_preflight
        .guard_import(&divergent_meta, |_| insert_session(divergent_session_id))
        .await
        .expect("same-version fingerprint mismatch routes to reviewed path on SQL Server");
    assert!(matches!(
        decision,
        AiBackupRestorePreflightDecision::SameVersionFingerprintMismatch { .. }
    ));
    let divergent_applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(database.clone()),
            decision
                .snapshot_module_fingerprint()
                .expect("divergent backup fingerprint"),
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile same-version fingerprint mismatch on SQL Server");
    assert!(divergent_applied.plan().plan().issues.iter().any(|issue| {
        issue.severity == AiRestoreIssueSeverity::Fatal
            && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
    }));
    recovery
        .acknowledge_reviewed_restore(
            divergent_applied.epoch_id(),
            "operator",
            "reviewed same-version fingerprint mismatch",
        )
        .await
        .expect("acknowledge same-version fingerprint mismatch on SQL Server");

    // 5. Backup with no identity takes the existing path.
    durable_database::execute_sql_server_batch(
        &server,
        "DELETE FROM [graphql_orm_ai_sessions]; DELETE FROM [graphql_orm_ai_runtime_recovery];",
    )
    .await
    .expect("reset SQL Server target tables for legacy case");
    let legacy_session_id = Uuid::new_v4();
    let (decision, _) = current_preflight
        .guard_import(&BTreeMap::new(), |_| insert_session(legacy_session_id))
        .await
        .expect("legacy backup without identity admitted on SQL Server");
    assert_eq!(
        decision,
        AiBackupRestorePreflightDecision::LegacyWithoutIdentity
    );
    let legacy_applied = recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(database.clone()),
            current_identity.fingerprint,
            Some("operator".to_owned()),
        )
        .await
        .expect("reconcile legacy SQL Server restore");
    recovery
        .acknowledge_reviewed_restore(
            legacy_applied.epoch_id(),
            "operator",
            "reviewed legacy restore",
        )
        .await
        .expect("acknowledge legacy SQL Server restore");

    drop(database);
    drop(server);
}

#[tokio::test]
async fn owned_database_session_triage_and_visit_tracking_roundtrip() {
    let Some((server, database)) = owned_database().await else {
        return;
    };
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities("ai-triage-parity-v1", "AI triage parity", module.entities())
        .await
        .expect("AI triage parity should plan");
    apply_parity_migration(&server, &database, &plan).await;
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(SystemClock))
        .readiness_proof()
        .await
        .expect("parity store should record live epoch");

    let now = OffsetDateTime::now_utc();
    let clock = Arc::new(FixedClock::new(now));
    let access: Arc<dyn AiAccessPolicy> = Arc::new(AllowAll);
    let protection_policy: Arc<dyn AiContentProtectionPolicyResolver> = Arc::new(ProtectionPolicy);
    let protector: Arc<dyn AiContentProtector> = Arc::new(DatabaseManagedContentProtector);
    let sessions = OrmAiSessionService::new(
        database.clone(),
        access.clone(),
        protection_policy.clone(),
        protector.clone(),
    )
    .with_clock(clock.clone());
    let triage = OrmAiSessionTriageService::new(database.clone(), access.clone(), clock.clone());

    let alice = AuthPrincipal::from(
        AuthUser::new("parity-alice".to_owned(), Uuid::new_v4())
            .with_scopes(vec!["ai:chat".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-parity".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    let bob = AuthPrincipal::from(
        AuthUser::new("parity-bob".to_owned(), Uuid::new_v4())
            .with_scopes(vec!["ai:chat".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-parity".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    let scope = AiScopeInput {
        kind: "workspace".to_owned(),
        id: "parity-triage".to_owned(),
        tenant_id: Some("tenant-parity".to_owned()),
    };

    let s1 = sessions
        .create_session(
            &alice,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope.clone(),
                title: Some("Parity 1".to_owned()),
            },
        )
        .await
        .expect("s1 should create");
    let s2 = sessions
        .create_session(
            &alice,
            CreateAiSessionInput {
                execution_selection: None,
                scope,
                title: Some("Parity 2".to_owned()),
            },
        )
        .await
        .expect("s2 should create");

    let pinned = triage
        .pin_session(
            &alice,
            PinAiSessionInput {
                session_id: s2.id,
                pin_order_key: Some("0001".to_owned()),
            },
        )
        .await
        .expect("pin should succeed");
    assert!(pinned.pinned);

    let snooze_until = now.unix_timestamp() + 120;
    let snoozed = triage
        .snooze_session(
            &alice,
            SnoozeAiSessionInput {
                session_id: s1.id,
                snoozed_until: snooze_until,
            },
        )
        .await
        .expect("snooze should succeed");
    assert!(snoozed.snoozed);

    let settled = triage
        .settle_session(&alice, SettleAiSessionInput { session_id: s2.id })
        .await
        .expect("settle should succeed");
    assert!(settled.settled);

    let visited = triage
        .mark_session_visited(
            &alice,
            MarkAiSessionVisitedInput {
                session_id: s2.id,
                visited_at: None,
            },
        )
        .await
        .expect("mark visited should succeed");
    assert!(!visited.unread);

    let listed = triage
        .list_triage_sessions(&alice, AiSessionTriageFilterInput::default(), 50)
        .await
        .expect("list triage sessions should succeed");
    assert_eq!(listed.entries.len(), 2);
    assert_eq!(listed.entries[0].session.id, s2.id);
    assert!(!listed.has_more);
    assert!(!listed.scan_truncated);

    // Cross-user isolation on owned PostgreSQL / MSSQL.
    assert_eq!(
        triage
            .session_triage(&bob, AiSessionId(s2.id))
            .await
            .expect("cross-user read should return None"),
        None
    );
    assert!(matches!(
        triage
            .unsettle_session(&bob, UnsettleAiSessionInput { session_id: s2.id })
            .await,
        Err(AiError::NotFound)
    ));

    // Advance clock past snooze_until and wake expired snoozes.
    let later_clock = Arc::new(FixedClock::new(now + Duration::seconds(180)));
    let later_triage = OrmAiSessionTriageService::new(database.clone(), access, later_clock);
    let report = later_triage
        .wake_expired_snoozes()
        .await
        .expect("snooze wakeup pass should succeed");
    assert_eq!(report.sessions_woken, 1);
    let after_wake = later_triage
        .session_triage(&alice, AiSessionId(s1.id))
        .await
        .expect("session triage read")
        .expect("session should be visible");
    assert!(!after_wake.snoozed);
    assert!(after_wake.last_snooze_wake_at.is_some());
}

#[tokio::test]
async fn owned_database_usage_rollup_and_external_ingestion_roundtrip() {
    use std::sync::Mutex;

    struct FixedUsageAccess(AiUsageReadAccess);

    #[async_trait]
    impl AiUsageAccessPolicy for FixedUsageAccess {
        async fn read_access(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
        ) -> AiUsageReadAccess {
            self.0
        }
    }

    struct AllowParityConfig;

    #[async_trait]
    impl AiConfigurationAccessPolicy for AllowParityConfig {
        async fn can_configure(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: AiConfigurationAction,
        ) -> bool {
            true
        }
    }

    struct ParityHarnessDiscovery(Mutex<Vec<AiInstalledHarnessView>>);

    #[async_trait]
    impl AiHarnessDiscoveryService for ParityHarnessDiscovery {
        async fn list_harnesses(
            &self,
            _principal: &AuthPrincipal,
            _scope: AiScope,
        ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    fn user_with_tenant(subject: &str, tenant_id: &str, now: OffsetDateTime) -> AuthPrincipal {
        let assurance = SessionAssurance::new(
            now,
            ["otp", "pwd"],
            Some("urn:durable-parity:loa:2".to_owned()),
            Some("postgres-parity".to_owned()),
            MfaAcceptance::Satisfied,
        )
        .expect("test assurance should validate");
        AuthPrincipal::from(
            AuthUser::new(subject.to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default().with_assurance(assurance))
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    auth_time: Some(now.unix_timestamp()),
                    amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                    acr: Some("urn:durable-parity:loa:2".to_owned()),
                    tenant_id: Some(tenant_id.to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        )
    }

    let Some((server, database)) = owned_database().await else {
        return;
    };
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-usage-rollup-parity-v1",
            "AI usage rollup parity",
            module.entities(),
        )
        .await
        .expect("AI usage rollup parity should plan");
    apply_parity_migration(&server, &database, &plan).await;
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(SystemClock))
        .readiness_proof()
        .await
        .expect("parity store should record live epoch");

    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let clock = Arc::new(FixedClock::new(now));
    let alice = principal(now);
    let bob = user_with_tenant("parity-bob", "durable-parity-tenant", now);
    let mallory_other_tenant = user_with_tenant("parity-mallory", "other-tenant", now);
    let scope = AiScope::new("tenant", "parity-usage").with_tenant_id("durable-parity-tenant");

    // 1. Exercise real ORM reconcile_with_usage_details (5 channels + harness attribution +
    //    auto-derived cache_savings_microunits) on owned PG/MSSQL.
    let mfa = RecentMfaPolicy {
        maximum_age: Duration::minutes(15),
        clock_skew: Duration::seconds(30),
        allowed_amr: vec!["otp".to_owned()],
        allowed_acr: vec!["urn:durable-parity:loa:2".to_owned()],
        required_amr: Vec::new(),
        required_context: None,
        match_mode: AssuranceMatchMode::All,
    };
    let pricing = OrmAiPricingService::new(
        database.clone(),
        Arc::new(AllowParityConfig),
        mfa,
        clock.clone(),
        AiPricingCatalogManagementLimits::new(1_000_000, 100_000_000, 10)
            .unwrap()
            .with_maximum_builtin_tool_microunits_per_call(1_000_000),
    );
    let policy = pricing
        .create_pricing_policy(
            &alice,
            CreateAiPricingPolicyInput {
                scope: AiScopeInput {
                    kind: scope.kind.clone(),
                    id: scope.id.clone(),
                    tenant_id: scope.tenant_id.clone(),
                },
                provider_kind: AiProviderKindInput::Anthropic,
                provider_model: "claude-sonnet-4-6".to_owned(),
                fixed_call_microunits: 100,
                input_microunits_per_million: 3_000_000,
                cached_input_microunits_per_million: 300_000,
                output_microunits_per_million: 15_000_000,
                web_search_microunits_per_call: 0,
                file_search_microunits_per_call: 0,
            },
        )
        .await
        .expect("pricing policy should create on owned PG/MSSQL");

    let budget_policy_limits = AiBudgetPolicyManagementLimits::new(
        AiBudgetAmounts {
            input_tokens: 100_000_000,
            output_tokens: 100_000_000,
            tool_units: 1_000,
            image_units: 1_000,
            cost_microunits: 100_000_000,
            runs: 1_000,
        },
        4,
    )
    .expect("budget policy limits should validate");
    OrmAiBudgetPolicyProvisioner::new(
        database.clone(),
        AiDeploymentActor::new("parity-usage").unwrap(),
        budget_policy_limits,
    )
    .ensure_budget_policy(AiDeploymentBudgetPolicy {
        scope: scope.clone(),
        principal_kind: None,
        principal_subject: None,
        interval: AiBudgetIntervalInput::Day,
        maximum_input_tokens: Some(100_000_000),
        maximum_output_tokens: Some(100_000_000),
        maximum_tool_units: Some(1_000),
        maximum_image_units: Some(1_000),
        maximum_cost_microunits: Some(100_000_000),
        maximum_runs: Some(1_000),
        enabled: true,
    })
    .await
    .expect("budget policy should provision");

    let sessions = OrmAiSessionService::new(
        database.clone(),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    )
    .with_clock(clock.clone());
    let session = sessions
        .create_session(
            &alice,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: scope.kind.clone(),
                    id: scope.id.clone(),
                    tenant_id: scope.tenant_id.clone(),
                },
                title: Some("parity usage session".to_owned()),
            },
        )
        .await
        .expect("session should create");
    sessions
        .send_message(
            &alice,
            SendAiMessageInput {
                session_id: session.id,
                text: "parity usage turn".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: vec![],
            },
        )
        .await
        .expect("message should enqueue run");
    let runs = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        AiRunServiceLimits::new(Duration::minutes(1), Duration::minutes(1), 16, 3, 3).unwrap(),
    );
    let lease = runs
        .claim_next("parity-usage-worker")
        .await
        .expect("claim")
        .expect("run lease");
    let running = runs.start(&lease).await.expect("start run");
    let budget = OrmAiBudgetService::new(
        database.clone(),
        clock,
        AiBudgetServiceLimits::new(
            AiBudgetAmounts {
                input_tokens: 100_000_000,
                output_tokens: 100_000_000,
                tool_units: 1_000,
                image_units: 1_000,
                cost_microunits: 100_000_000,
                runs: 10,
            },
            Duration::minutes(10),
            Duration::minutes(10),
            8,
            4,
        )
        .unwrap(),
    );
    let res_alice = ResolvedPrincipal::new(alice.reference(), alice.clone(), now).unwrap();
    let reservation = budget
        .reserve(
            &res_alice,
            AiBudgetReservationRequest {
                scope: scope.clone(),
                session_id: AiSessionId(session.id),
                run_id: running.run_id(),
                attempt_id: running.attempt_id(),
                lease_generation: running.lease_generation(),
                provider_kind: ProviderKind::Anthropic,
                model: "claude-sonnet-4-6".to_owned(),
                reasoning_effort: ModelReasoningEffort::Unspecified,
                pricing_policy_version: policy.version_reference.clone(),
                estimate: AiBudgetAmounts {
                    input_tokens: 1_100_000,
                    output_tokens: 110_000,
                    tool_units: 1,
                    image_units: 0,
                    cost_microunits: 4_000_000,
                    runs: 1,
                },
                idempotency_key: format!("parity-usage-idem-{}", Uuid::new_v4()),
                expires_at: now + Duration::seconds(30),
            },
        )
        .await
        .expect("budget reservation should succeed");
    budget
        .reconcile_with_usage_details(
            &res_alice,
            AiBudgetReconciliation {
                reservation_id: reservation.id(),
                attempt_id: running.attempt_id(),
                lease_generation: running.lease_generation(),
                actual: Some(AiBudgetAmounts {
                    input_tokens: 1_000_000,
                    output_tokens: 100_000,
                    tool_units: 1,
                    image_units: 0,
                    cost_microunits: 3_150_100,
                    runs: 1,
                }),
                cached_input_tokens: Some(500_000),
                outcome: AiBudgetReconciliationOutcome::Commit,
            },
            AiUsageRecordingDetails::new()
                .with_cache_write_input_tokens(100_000)
                .with_reasoning_output_tokens(30_000)
                .with_harness_kind(AiHarnessDriverKind::claude_code())
                .with_provider_instance_id(AiHarnessInstanceId::new("claude-parity").unwrap()),
        )
        .await
        .expect("ORM reconcile_with_usage_details should succeed on owned PG/MSSQL");

    // 2. Server-side per-instance consent verification for external usage ingestion.
    let discovery = Arc::new(ParityHarnessDiscovery(Mutex::new(vec![
        AiInstalledHarnessView {
            instance_id: "codex-primary".to_owned(),
            driver_kind: AiHarnessDriverKind::CODEX.to_owned(),
            display_name: "Codex Primary".to_owned(),
            enabled: true,
            installed: true,
            observed_version: Some("1.0.0".to_owned()),
            readiness: AiHarnessReadiness::Ready,
            usage_access: AiHarnessUsageAccess::Allowed,
            capabilities: AiHarnessCapabilitiesView::default(),
        },
        AiInstalledHarnessView {
            instance_id: "claude-denied".to_owned(),
            driver_kind: AiHarnessDriverKind::CLAUDE_CODE.to_owned(),
            display_name: "Claude Denied".to_owned(),
            enabled: true,
            installed: true,
            observed_version: Some("1.0.0".to_owned()),
            readiness: AiHarnessReadiness::Ready,
            usage_access: AiHarnessUsageAccess::Denied,
            capabilities: AiHarnessCapabilitiesView::default(),
        },
    ])));
    let ingest = OrmAiExternalUsageIngestionService::new(database.clone(), discovery);
    let ts = now.unix_timestamp();

    let denied_ingest = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "parity-denied-1",
                    AiHarnessDriverKind::claude_code(),
                    AiHarnessInstanceId::new("claude-denied").unwrap(),
                    ProviderKind::Anthropic,
                    "claude-denied-sess",
                    "claude-sonnet-4-6",
                    ts,
                )
                .with_tokens(10, 0, 0, 5, 0),
            ],
        ))
        .await
        .expect_err("denied instance must be refused server-side");
    assert!(matches!(denied_ingest, AiError::Forbidden));

    let alice_ext_record = AiExternalUsageRecordInput::new(
        "parity-dedupe-1",
        AiHarnessDriverKind::codex(),
        AiHarnessInstanceId::new("codex-primary").unwrap(),
        ProviderKind::LocalHarness,
        "codex-sess-alice",
        "gpt-5-codex",
        ts,
    )
    .with_tokens(1_000, 400, 50, 200, 100)
    .with_cost_microunits(12_345)
    .with_cache_savings_microunits(2_000);

    let outcome = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![alice_ext_record.clone()],
        ))
        .await
        .expect("external usage ingestion should succeed on owned Postgres/MSSQL");
    assert_eq!(outcome.inserted_count, 1);
    assert_eq!(outcome.duplicate_skipped_count, 0);

    // Exact replay is idempotent.
    let replay = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![alice_ext_record],
        ))
        .await
        .expect("exact replay should succeed");
    assert_eq!(replay.inserted_count, 0);
    assert_eq!(replay.duplicate_skipped_count, 1);

    // Bob ingests a second external record in the same scope (for OwnPrincipal isolation checks).
    let bob_outcome = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            bob.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "parity-dedupe-bob",
                    AiHarnessDriverKind::codex(),
                    AiHarnessInstanceId::new("codex-primary").unwrap(),
                    ProviderKind::LocalHarness,
                    "codex-sess-bob",
                    "gpt-5-codex",
                    ts,
                )
                .with_tokens(500, 100, 0, 80, 20)
                .with_cost_microunits(4_000)
                .with_cache_savings_microunits(500),
            ],
        ))
        .await
        .expect("bob external ingestion should succeed");
    assert_eq!(bob_outcome.inserted_count, 1);

    // 3. WholeScope rollup combines ORM + both External rows accurately.
    let whole_service = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let rollup = whole_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(ts - 3600, ts + 3600)
                    .with_time_bucket(AiUsageTimeBucket::Hour)
                    .with_timezone("America/New_York")
                    .with_group_by(vec![
                        AiUsageRollupDimension::Source,
                        AiUsageRollupDimension::HarnessKind,
                        AiUsageRollupDimension::ProviderModel,
                        AiUsageRollupDimension::PrincipalSubject,
                    ])
                    .with_source(AiUsageSourceFilter::All),
            )
            .expect("rollup query should validate"),
        )
        .await
        .expect("rollup query should succeed on owned Postgres/MSSQL");
    // 3 distinct sessions: alice ORM session + alice external session + bob external session.
    assert_eq!(rollup.distinct_session_count, 3);
    assert_eq!(rollup.totals.record_count, 3);
    // Tokens: ORM 1_100_000 + Alice ext 1_750 + Bob ext 700 = 1_102_450.
    assert_eq!(rollup.totals.total_tokens, 1_102_450);
    // Cost: ORM 3_150_100 + Alice ext 12_345 + Bob ext 4_000 = 3_166_445.
    assert_eq!(rollup.totals.cost_microunits, 3_166_445);
    // Cache savings: ORM auto-derived 1_350_000 + Alice ext 2_000 + Bob ext 500 = 1_352_500.
    assert_eq!(rollup.totals.cache_savings_microunits, 1_352_500);
    assert_eq!(rollup.buckets.len(), 3);

    // 4. OwnPrincipal isolates both rollup and details (ORM + External) and redacts identity.
    let own_service = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::OwnPrincipal)),
    );
    let own_rollup = own_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(ts - 3600, ts + 3600)
                    .with_group_by(vec![AiUsageRollupDimension::PrincipalSubject])
                    .with_source(AiUsageSourceFilter::All),
            )
            .unwrap(),
        )
        .await
        .expect("OwnPrincipal rollup should succeed");
    assert_eq!(own_rollup.totals.record_count, 2);
    assert_eq!(own_rollup.distinct_session_count, 2);
    assert!(
        own_rollup
            .buckets
            .iter()
            .all(|b| b.principal_subject.is_none() && b.principal_kind.is_none()),
        "OwnPrincipal must redact principal identity"
    );

    let own_orm_details = own_service
        .usage_details(
            &alice,
            scope.clone(),
            AiUsageDetailFilter::validate(
                AiUsageDetailFilterInput::new().with_source(AiUsageRecordSource::Orm),
            )
            .unwrap(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("OwnPrincipal ORM details should succeed");
    assert_eq!(own_orm_details.edges.len(), 1);
    assert_eq!(
        own_orm_details.edges[0].node.cache_savings_microunits,
        Some(1_350_000)
    );
    assert_eq!(
        own_orm_details.edges[0].node.reasoning_output_tokens,
        30_000
    );

    let own_ext_details = own_service
        .usage_details(
            &alice,
            scope.clone(),
            AiUsageDetailFilter::validate(
                AiUsageDetailFilterInput::new().with_source(AiUsageRecordSource::External),
            )
            .unwrap(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("OwnPrincipal External details should succeed");
    assert_eq!(own_ext_details.edges.len(), 1);
    assert_eq!(
        own_ext_details.edges[0].node.dedupe_key.as_deref(),
        Some("parity-dedupe-1")
    );

    let cross_subject = own_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(ts - 3600, ts + 3600)
                    .with_principal_subject("parity-bob"),
            )
            .unwrap(),
        )
        .await
        .expect_err("OwnPrincipal must refuse filtering by another principal");
    assert!(matches!(cross_subject, AiError::Forbidden));

    // 5. Cross-tenant requests fail closed on both usage_rollup and usage_details.
    let cross_tenant_rollup = whole_service
        .usage_rollup(
            &mallory_other_tenant,
            scope.clone(),
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput::new(ts - 3600, ts + 3600))
                .unwrap(),
        )
        .await
        .expect_err("cross-tenant rollup must fail closed");
    assert!(matches!(cross_tenant_rollup, AiError::Forbidden));

    let cross_tenant_details = whole_service
        .usage_details(
            &mallory_other_tenant,
            scope,
            AiUsageDetailFilter::default(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect_err("cross-tenant details must fail closed");
    assert!(matches!(cross_tenant_details, AiError::Forbidden));
}

#[tokio::test]
async fn owned_database_0_88_0_to_0_90_0_usage_upgrade_is_non_destructive() {
    use graphql_orm::graphql::orm::{
        MigrationRisk, MigrationStep, OrmBackend, SchemaModel, SchemaModuleCatalog, SqlValue,
        WriteBackend,
    };

    struct FixedWholeScopeAccess;

    #[async_trait]
    impl AiUsageAccessPolicy for FixedWholeScopeAccess {
        async fn read_access(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
        ) -> AiUsageReadAccess {
            AiUsageReadAccess::WholeScope
        }
    }

    let Some((server, database)) = owned_database().await else {
        return;
    };
    let module = AiSchemaModule;
    let catalog = SchemaModuleCatalog::compose(&[&module]).expect("AI module should compose");
    let target_090 = catalog.schema_model();

    #[cfg(not(feature = "_mssql"))]
    const USAGE_TABLE: &str = "graphql_orm_ai_usage_entries";
    #[cfg(feature = "_mssql")]
    const USAGE_TABLE: &str = "[graphql_orm_ai_usage_entries]";
    #[cfg(not(feature = "_mssql"))]
    const EXTERNAL_USAGE_TABLE: &str = "graphql_orm_ai_external_usage_entries";
    #[cfg(feature = "_mssql")]
    const EXTERNAL_USAGE_TABLE: &str = "[graphql_orm_ai_external_usage_entries]";

    // Construct the exact physical 0.88.0 schema model (52 tables, no external usage table,
    // and graphql_orm_ai_usage_entries without the 5 new 0.90.0 columns or the later indexes).
    let mut legacy_088 = target_090.clone();
    legacy_088
        .tables
        .retain(|table| table.table_name != EXTERNAL_USAGE_TABLE);
    assert_eq!(legacy_088.tables.len(), 52);
    let legacy_usage = legacy_088
        .tables
        .iter_mut()
        .find(|table| table.table_name == USAGE_TABLE)
        .expect("0.88.0 schema should contain usage entries table");
    legacy_usage.columns.retain(|column| {
        !matches!(
            column.name.as_str(),
            "cache_write_input_tokens"
                | "reasoning_output_tokens"
                | "harness_kind"
                | "provider_instance_id"
                | "cache_savings_microunits"
        )
    });
    legacy_usage.indexes.retain(|index| {
        index.name != "idx_graphql_orm_ai_usage_entries_created_id"
            && index.name != "idx_graphql_orm_ai_usage_entries_scope_created"
            && !index
                .columns
                .iter()
                .any(|col| matches!(*col, "harness_kind" | "provider_instance_id"))
    });
    #[cfg(feature = "_mssql")]
    for legacy_col in ["scope_kind", "scope_id", "tenant_id"] {
        assert!(
            legacy_usage
                .columns
                .iter()
                .any(|column| { column.name == legacy_col && column.sql_type == "NVARCHAR(MAX)" }),
            "0.88.0 MSSQL fixture {legacy_col} must be NVARCHAR(MAX)"
        );
    }

    let initial_088 = database
        .schema()
        .plan_migration(
            "ai-088-parity",
            "AI 0.88.0 schema",
            &SchemaModel::from_entities(&[]),
            &legacy_088,
        )
        .expect("0.88.0 schema should plan");
    apply_parity_migration(&server, &database, &initial_088).await;

    // Seed a real 0.88.0 usage row before upgrading.
    let legacy_usage_id = Uuid::new_v4();
    let legacy_reservation_id = Uuid::new_v4();
    let legacy_session_id = Uuid::new_v4();
    let legacy_ts: i64 = 1_780_000_000;
    let [p1, p2, p3, p4] = [1, 2, 3, 4].map(AiOrmBackend::placeholder);
    AiOrmBackend::execute_with_binds(
        database.pool(),
        &format!(
            "INSERT INTO {USAGE_TABLE} \
             (id, budget_reservation_id, scope_kind, scope_id, tenant_id, principal_kind, \
              principal_subject, session_id, run_id, provider_kind, provider_model, \
              input_tokens, cached_input_tokens, output_tokens, tool_units, image_units, \
              cost_microunits, created_at) \
             VALUES ({p1}, {p2}, 'tenant', 'ws-088-upgrade', 'durable-parity-tenant', 'user', \
                     'postgres-parity-owner', {p3}, NULL, 'openai', 'gpt-5', 1000, 250, 300, \
                     1, 0, 5000, {p4})"
        ),
        &[
            SqlValue::Uuid(legacy_usage_id),
            SqlValue::Uuid(legacy_reservation_id),
            SqlValue::Uuid(legacy_session_id),
            SqlValue::Int(legacy_ts),
        ],
    )
    .await
    .expect("0.88.0 usage row should insert on owned PG/MSSQL");

    // Plan the 0.88.0 -> 0.90.0 upgrade against the live owned PG/MSSQL database.
    // Must be 100% Additive: ZERO Destructive steps, ZERO Risky steps, ZERO AlterColumn steps.
    let upgrade = database
        .schema()
        .plan_migration_to_entities(
            "ai-090-parity-upgrade",
            "AI 0.90.0 additive upgrade",
            module.entities(),
        )
        .await
        .expect("0.88.0 -> 0.90.0 upgrade should plan on owned PG/MSSQL");
    assert!(
        !upgrade.steps.is_empty(),
        "upgrade must add columns, index, and external usage table"
    );
    assert!(
        upgrade
            .steps
            .iter()
            .all(|step| step.risk == MigrationRisk::Additive),
        "0.88.0 -> 0.90.0 upgrade must be strictly Additive on PG and MSSQL: {:?}",
        upgrade.steps
    );
    assert!(
        !upgrade
            .steps
            .iter()
            .any(|step| matches!(step.step, MigrationStep::AlterColumn { .. })),
        "0.88.0 -> 0.90.0 upgrade must not alter any existing column: {:?}",
        upgrade.steps
    );

    apply_parity_migration(&server, &database, &upgrade).await;

    let replan = database
        .schema()
        .plan_migration_to_entities(
            "ai-090-parity-replan",
            "AI 0.90.0 replan",
            module.entities(),
        )
        .await
        .expect("replan after 0.90.0 upgrade should succeed");
    assert!(
        replan.steps.is_empty(),
        "replan after upgrade must be empty: {:?}",
        replan.statements
    );

    // Verify the pre-upgrade 0.88.0 row survived intact with defaulted 0 sub-channels.
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = principal(now);
    let scope = AiScope::new("tenant", "ws-088-upgrade").with_tenant_id("durable-parity-tenant");
    let rollups = OrmAiUsageRollupService::new(database, Arc::new(FixedWholeScopeAccess));
    let rollup = rollups
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(legacy_ts - 3600, legacy_ts + 3600)
                    .with_time_bucket(AiUsageTimeBucket::Hour)
                    .with_timezone("UTC")
                    .with_source(AiUsageSourceFilter::All),
            )
            .unwrap(),
        )
        .await
        .expect("rollup over upgraded 0.88.0 row should succeed");
    assert_eq!(rollup.distinct_session_count, 1);
    assert_eq!(rollup.totals.record_count, 1);
    assert_eq!(rollup.totals.uncached_input_tokens, 750);
    assert_eq!(rollup.totals.cached_input_tokens, 250);
    assert_eq!(rollup.totals.cache_write_input_tokens, 0);
    assert_eq!(rollup.totals.output_tokens, 300);
    assert_eq!(rollup.totals.reasoning_output_tokens, 0);
    assert_eq!(rollup.totals.total_tokens, 1_300);
    assert_eq!(rollup.totals.cost_microunits, 5_000);
    assert_eq!(rollup.totals.cache_savings_microunits, 0);

    let details = rollups
        .usage_details(
            &alice,
            scope,
            AiUsageDetailFilter::default(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("usage details over upgraded 0.88.0 row should succeed");
    assert_eq!(details.edges.len(), 1);
    assert_eq!(details.edges[0].node.id, legacy_usage_id);
    assert_eq!(details.edges[0].node.session_id, Some(legacy_session_id));
    assert_eq!(details.edges[0].node.cache_write_input_tokens, 0);
    assert_eq!(details.edges[0].node.reasoning_output_tokens, 0);
    assert_eq!(details.edges[0].node.harness_kind, None);
    assert_eq!(details.edges[0].node.provider_instance_id, None);
    assert_eq!(details.edges[0].node.cache_savings_microunits, None);
}

#[tokio::test]
async fn owned_database_scope_bounds_fit_mssql_index_key_limit() {
    use std::sync::Mutex;

    struct AllowParityConfig;

    #[async_trait]
    impl AiConfigurationAccessPolicy for AllowParityConfig {
        async fn can_configure(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: AiConfigurationAction,
        ) -> bool {
            true
        }
    }

    struct ParityHarnessDiscovery(Mutex<Vec<AiInstalledHarnessView>>);

    #[async_trait]
    impl AiHarnessDiscoveryService for ParityHarnessDiscovery {
        async fn list_harnesses(
            &self,
            _principal: &AuthPrincipal,
            _scope: AiScope,
        ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    fn user_with_opt_tenant(
        subject: &str,
        tenant_id: Option<String>,
        now: OffsetDateTime,
    ) -> AuthPrincipal {
        let assurance = SessionAssurance::new(
            now,
            ["otp", "pwd"],
            Some("urn:durable-parity:loa:2".to_owned()),
            Some("scope-bounds-parity".to_owned()),
            MfaAcceptance::Satisfied,
        )
        .expect("test assurance should validate");
        AuthPrincipal::from(
            AuthUser::new(subject.to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default().with_assurance(assurance))
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    auth_time: Some(now.unix_timestamp()),
                    amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                    acr: Some("urn:durable-parity:loa:2".to_owned()),
                    tenant_id,
                    ..AccessTokenMetadata::default()
                }),
        )
    }

    let Some((server, database)) = owned_database().await else {
        return;
    };
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-scope-bounds-parity-v1",
            "AI scope bounds parity",
            module.entities(),
        )
        .await
        .expect("AI scope bounds parity should plan");
    apply_parity_migration(&server, &database, &plan).await;

    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let clock = Arc::new(FixedClock::new(now));
    OrmAiRuntimeRecoveryService::new(database.clone(), clock.clone())
        .readiness_proof()
        .await
        .expect("parity store should record live epoch");

    let mfa = RecentMfaPolicy {
        maximum_age: Duration::minutes(15),
        clock_skew: Duration::seconds(30),
        allowed_amr: vec!["otp".to_owned()],
        allowed_acr: vec!["urn:durable-parity:loa:2".to_owned()],
        required_amr: Vec::new(),
        required_context: None,
        match_mode: AssuranceMatchMode::All,
    };
    let pricing = OrmAiPricingService::new(
        database.clone(),
        Arc::new(AllowParityConfig),
        mfa,
        clock.clone(),
        AiPricingCatalogManagementLimits::new(1_000_000, 100_000_000, 10)
            .expect("pricing limits should validate"),
    );
    let budget_policy_limits = AiBudgetPolicyManagementLimits::new(
        AiBudgetAmounts {
            input_tokens: 100_000_000,
            output_tokens: 100_000_000,
            tool_units: 1_000,
            image_units: 1_000,
            cost_microunits: 100_000_000,
            runs: 1_000,
        },
        4,
    )
    .expect("budget policy limits should validate");
    let provisioner = OrmAiBudgetPolicyProvisioner::new(
        database.clone(),
        AiDeploymentActor::new("scope-bounds-parity").unwrap(),
        budget_policy_limits,
    );
    let sessions = OrmAiSessionService::new(
        database.clone(),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    )
    .with_clock(clock.clone());
    let runs = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 4)
            .expect("run limits should validate"),
    );
    let budgets = OrmAiBudgetService::new(
        database.clone(),
        clock.clone(),
        AiBudgetServiceLimits::new(
            AiBudgetAmounts {
                input_tokens: 100_000_000,
                output_tokens: 100_000_000,
                tool_units: 1_000,
                image_units: 1_000,
                cost_microunits: 100_000_000,
                runs: 10,
            },
            Duration::minutes(10),
            Duration::minutes(10),
            8,
            4,
        )
        .unwrap(),
    );
    let discovery = Arc::new(ParityHarnessDiscovery(Mutex::new(vec![
        AiInstalledHarnessView {
            instance_id: "codex-scope-parity".to_owned(),
            driver_kind: "codex".to_owned(),
            display_name: "Codex Scope Parity".to_owned(),
            enabled: true,
            installed: true,
            observed_version: Some("1.0.0".to_owned()),
            readiness: AiHarnessReadiness::Ready,
            usage_access: AiHarnessUsageAccess::Allowed,
            capabilities: AiHarnessCapabilitiesView::default(),
        },
    ])));
    let ingestion = OrmAiExternalUsageIngestionService::new(database.clone(), discovery);

    // 1. Maximum-allowed 3-part scope: kind=128, id=320, tenant=320 (1,536 UTF-16 bytes).
    //    Must insert cleanly into `graphql_orm_ai_budget_reservations` (exercising
    //    `idx_graphql_orm_ai_budget_reservations_scope_state` on MSSQL's 1,700-byte limit)
    //    AND into `graphql_orm_ai_external_usage_entries`.
    let max_kind = "k".repeat(128);
    let max_id = "s".repeat(320);
    let max_tenant = "t".repeat(320);
    let max_scope =
        AiScope::new(max_kind.clone(), max_id.clone()).with_tenant_id(max_tenant.clone());
    let max_owner = user_with_opt_tenant("scope-max-owner", Some(max_tenant.clone()), now);
    let resolved_max_owner =
        ResolvedPrincipal::new(max_owner.reference(), max_owner.clone(), now).unwrap();

    let price_policy = pricing
        .create_pricing_policy(
            &max_owner,
            CreateAiPricingPolicyInput {
                scope: AiScopeInput {
                    kind: max_kind.clone(),
                    id: max_id.clone(),
                    tenant_id: Some(max_tenant.clone()),
                },
                provider_kind: AiProviderKindInput::OpenAi,
                provider_model: "gpt-5.4".to_owned(),
                fixed_call_microunits: 0,
                input_microunits_per_million: 1_000_000,
                cached_input_microunits_per_million: 200_000,
                output_microunits_per_million: 2_000_000,
                web_search_microunits_per_call: 0,
                file_search_microunits_per_call: 0,
            },
        )
        .await
        .expect("pricing policy with maximum-allowed scope should create");
    provisioner
        .ensure_budget_policy(AiDeploymentBudgetPolicy {
            scope: max_scope.clone(),
            principal_kind: None,
            principal_subject: None,
            interval: AiBudgetIntervalInput::Day,
            maximum_input_tokens: Some(1_000_000),
            maximum_output_tokens: Some(1_000_000),
            maximum_tool_units: Some(100),
            maximum_image_units: Some(100),
            maximum_cost_microunits: Some(10_000_000),
            maximum_runs: Some(100),
            enabled: true,
        })
        .await
        .expect("budget policy with maximum-allowed scope should provision");
    let session = sessions
        .create_session(
            &max_owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: max_kind.clone(),
                    id: max_id.clone(),
                    tenant_id: Some(max_tenant.clone()),
                },
                title: Some("Max scope".to_owned()),
            },
        )
        .await
        .expect("session with maximum-allowed scope should create");
    let sent = sessions
        .send_message(
            &max_owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Max scope test".to_owned(),
                attachment_ids: Vec::new(),
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("message should queue run");
    let lease = runs
        .claim_next("scope-max-worker")
        .await
        .expect("claim_next should succeed")
        .expect("queued run should claim");
    assert_eq!(lease.run_id(), AiRunId(sent.run_id));
    let running = runs.start(&lease).await.expect("start run");

    let reservation = budgets
        .reserve(
            &resolved_max_owner,
            AiBudgetReservationRequest {
                scope: max_scope.clone(),
                session_id: AiSessionId(session.id),
                run_id: running.run_id(),
                attempt_id: running.attempt_id(),
                lease_generation: running.lease_generation(),
                provider_kind: ProviderKind::OpenAi,
                model: "gpt-5.4".to_owned(),
                reasoning_effort: ModelReasoningEffort::Unspecified,
                pricing_policy_version: price_policy.version_reference.clone(),
                estimate: AiBudgetAmounts {
                    input_tokens: 1_000,
                    output_tokens: 500,
                    tool_units: 0,
                    image_units: 0,
                    cost_microunits: 2_000,
                    runs: 1,
                },
                idempotency_key: format!("max-scope-res-{}", Uuid::new_v4()),
                expires_at: now + Duration::minutes(5),
            },
        )
        .await
        .expect(
            "budget reservation with maximum-allowed 3-part scope must succeed on PG and MSSQL",
        );
    assert_eq!(reservation.state(), AiBudgetReservationState::Reserved);

    let ext_outcome = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            max_scope,
            max_owner.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-max-3part-parity",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-scope-parity").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-max-3part",
                    "gpt-5.4",
                    now.unix_timestamp(),
                )
                .with_tokens(50, 0, 0, 10, 0),
            ],
        ))
        .await
        .expect("external ingest with maximum-allowed 3-part scope must succeed on PG and MSSQL");
    assert_eq!(ext_outcome.inserted_count, 1);

    // 2. Maximum-allowed single-column scope without tenant (128 + 450 UTF-16 units).
    let max_single_scope = AiScope::new(max_kind.clone(), "s".repeat(450));
    let no_tenant_owner = user_with_opt_tenant("scope-notenant-owner", None, now);
    let ext_single = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            max_single_scope,
            no_tenant_owner.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-max-single-parity",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-scope-parity").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-max-single",
                    "gpt-5.4",
                    now.unix_timestamp(),
                )
                .with_tokens(40, 0, 0, 10, 0),
            ],
        ))
        .await
        .expect(
            "external ingest with 450-unit scope_id and no tenant must succeed on PG and MSSQL",
        );
    assert_eq!(ext_single.inserted_count, 1);

    // 3. Over-maximum scopes must fail with typed `AiError::InvalidInput` BEFORE any DB write.
    let over_combined = AiScope::new(max_kind, "s".repeat(321)).with_tenant_id(max_tenant);
    let err = budgets
        .reserve(
            &resolved_max_owner,
            AiBudgetReservationRequest {
                scope: over_combined.clone(),
                session_id: AiSessionId(session.id),
                run_id: running.run_id(),
                attempt_id: running.attempt_id(),
                lease_generation: running.lease_generation(),
                provider_kind: ProviderKind::OpenAi,
                model: "gpt-5.4".to_owned(),
                reasoning_effort: ModelReasoningEffort::Unspecified,
                pricing_policy_version: price_policy.version_reference.clone(),
                estimate: AiBudgetAmounts {
                    input_tokens: 1_000,
                    output_tokens: 500,
                    tool_units: 0,
                    image_units: 0,
                    cost_microunits: 2_000,
                    runs: 1,
                },
                idempotency_key: format!("over-scope-res-{}", Uuid::new_v4()),
                expires_at: now + Duration::minutes(5),
            },
        )
        .await
        .expect_err("over-combined-budget scope must fail validation before DB insert");
    assert!(matches!(err, AiError::InvalidInput(_)));

    let err = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            over_combined,
            max_owner,
            vec![AiExternalUsageRecordInput::new(
                "dedupe-over-combined-parity",
                AiHarnessDriverKind::new("codex").unwrap(),
                AiHarnessInstanceId::new("codex-scope-parity").unwrap(),
                ProviderKind::OpenAi,
                "ext-over-1",
                "gpt-5.4",
                now.unix_timestamp(),
            )],
        ))
        .await
        .expect_err("over-combined-budget scope must fail external ingest validation");
    assert!(matches!(err, AiError::InvalidInput(_)));

    let over_column = AiScope::new("tenant", "s".repeat(451));
    let err = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            over_column,
            no_tenant_owner,
            vec![AiExternalUsageRecordInput::new(
                "dedupe-over-column-parity",
                AiHarnessDriverKind::new("codex").unwrap(),
                AiHarnessInstanceId::new("codex-scope-parity").unwrap(),
                ProviderKind::OpenAi,
                "ext-over-2",
                "gpt-5.4",
                now.unix_timestamp(),
            )],
        ))
        .await
        .expect_err("over-450-unit scope_id must fail validation before DB insert");
    assert!(matches!(err, AiError::InvalidInput(_)));
}

#[tokio::test]
async fn owned_database_external_usage_concurrent_duplicate_ingest_and_atomic_conflict() {
    use std::sync::Mutex;

    struct FixedWholeScopeAccess;

    #[async_trait]
    impl AiUsageAccessPolicy for FixedWholeScopeAccess {
        async fn read_access(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
        ) -> AiUsageReadAccess {
            AiUsageReadAccess::WholeScope
        }
    }

    struct ParityHarnessDiscovery(Mutex<Vec<AiInstalledHarnessView>>);

    #[async_trait]
    impl AiHarnessDiscoveryService for ParityHarnessDiscovery {
        async fn list_harnesses(
            &self,
            _principal: &AuthPrincipal,
            _scope: AiScope,
        ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    let Some((server, database)) = owned_database().await else {
        return;
    };
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-ext-usage-conc-parity-v1",
            "AI external usage concurrency parity",
            module.entities(),
        )
        .await
        .expect("concurrency parity schema should plan");
    apply_parity_migration(&server, &database, &plan).await;
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(SystemClock))
        .readiness_proof()
        .await
        .expect("parity store should record live epoch");

    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = principal(now);
    let scope =
        AiScope::new("tenant", "ws-concurrent-ingest").with_tenant_id("durable-parity-tenant");
    let discovery = Arc::new(ParityHarnessDiscovery(Mutex::new(vec![
        AiInstalledHarnessView {
            instance_id: "codex-conc-parity".to_owned(),
            driver_kind: "codex".to_owned(),
            display_name: "Codex Concurrent Parity".to_owned(),
            enabled: true,
            installed: true,
            observed_version: Some("1.0.0".to_owned()),
            readiness: AiHarnessReadiness::Ready,
            usage_access: AiHarnessUsageAccess::Allowed,
            capabilities: AiHarnessCapabilitiesView::default(),
        },
    ])));
    let ingestion = Arc::new(OrmAiExternalUsageIngestionService::new(
        database.clone(),
        discovery,
    ));
    let rollups = OrmAiUsageRollupService::new(database, Arc::new(FixedWholeScopeAccess));

    // 1. Race 4 concurrent writers submitting identical overlapping batches on
    //    owned PostgreSQL / MSSQL. The losers see a unique violation on
    //    PostgreSQL and a deadlock on SQL Server; both must retry so all
    //    callers succeed idempotently.
    let base_ts = now.unix_timestamp();
    let batch: Vec<AiExternalUsageRecordInput> = (0..6)
        .map(|idx| {
            AiExternalUsageRecordInput::new(
                format!("conc-dedupe-{idx:02}"),
                AiHarnessDriverKind::new("codex").unwrap(),
                AiHarnessInstanceId::new("codex-conc-parity").unwrap(),
                ProviderKind::OpenAi,
                format!("ext-conc-sess-{}", idx % 2),
                "gpt-5.4",
                base_ts + idx,
            )
            .with_tokens(100, 20, 5, 30, 10)
            .with_cost_microunits(1_500)
        })
        .collect();

    let writers = 4usize;
    let barrier = Arc::new(tokio::sync::Barrier::new(writers));
    let mut handles = Vec::with_capacity(writers);
    for _ in 0..writers {
        let ingestion = Arc::clone(&ingestion);
        let barrier = Arc::clone(&barrier);
        let scope = scope.clone();
        let alice = alice.clone();
        let batch = batch.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            ingestion
                .ingest_external_usage(AiExternalUsageIngestionRequest::new(scope, alice, batch))
                .await
        }));
    }

    let mut total_inserted = 0usize;
    let mut total_skipped = 0usize;
    for handle in handles {
        let outcome = handle
            .await
            .expect("concurrent ingest task should not panic")
            .expect("concurrent duplicate ingest must succeed via ConstraintViolation retry");
        assert_eq!(outcome.inserted_count + outcome.duplicate_skipped_count, 6);
        total_inserted += outcome.inserted_count;
        total_skipped += outcome.duplicate_skipped_count;
    }
    assert_eq!(
        total_inserted, 6,
        "each unique record inserted exactly once"
    );
    assert_eq!(
        total_skipped,
        6 * (writers - 1),
        "all duplicate races skipped idempotently"
    );

    // 2. Atomic batch rollback on conflict partway through a batch on PG/MSSQL:
    //    record #0 (`conc-aaa-rollback-check`, sorts first) must roll back when
    //    record #1 (`conc-dedupe-00`) conflicts on token count.
    let err = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "conc-aaa-rollback-check",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-conc-parity").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-conc-rollback",
                    "gpt-5.4",
                    base_ts + 100,
                )
                .with_tokens(999, 0, 0, 111, 0),
                AiExternalUsageRecordInput::new(
                    "conc-dedupe-00",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-conc-parity").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-conc-sess-0",
                    "gpt-5.4",
                    base_ts,
                )
                .with_tokens(888, 20, 5, 30, 10),
            ],
        ))
        .await
        .expect_err("payload conflict partway through batch must fail with Conflict");
    assert!(matches!(err, AiError::Conflict));

    let rollup = rollups
        .usage_rollup(
            &alice,
            scope,
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(base_ts - 60, base_ts + 3600)
                    .with_timezone("UTC")
                    .with_source(AiUsageSourceFilter::ExternalOnly),
            )
            .unwrap(),
        )
        .await
        .expect("rollup after concurrent ingest and rollback should succeed");
    assert_eq!(rollup.totals.record_count, 6);
    assert_eq!(rollup.totals.uncached_input_tokens, 600);
    assert_eq!(rollup.totals.cached_input_tokens, 120);
    assert_eq!(rollup.totals.cache_write_input_tokens, 30);
    assert_eq!(rollup.totals.output_tokens, 180);
    assert_eq!(rollup.totals.reasoning_output_tokens, 60);
    assert_eq!(rollup.totals.cost_microunits, 9_000);
    assert_eq!(rollup.distinct_session_count, 2);
}
