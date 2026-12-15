use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::ApplyOptions;
use graphql_orm::graphql::orm::OrmSchemaModule;
use graphql_orm::prelude::Database;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::service::OrmAiContextCompactionService;
use super::types::{AiContextCompactionLimits, AiPreparedContextCompaction};
use crate::AiOrmBackend;
use crate::persistence::{
    AiMessageBlockRecord, AiMessageRecord, AiRunRecord, AiSessionRecord,
    CreateAiMessageBlockRecordInput, CreateAiMessageRecordInput, CreateAiRunRecordInput,
    CreateAiSessionRecordInput,
};
use crate::{
    AiAccessDecision, AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiDestinationTrust, AiEgressCapability, AiError, AiRunLease, AiRunServiceLimits, AiRunState,
    AiSchemaModule, AiScope, AiSessionAction, AiSessionId, DatabaseManagedContentProtector,
    OrmAiRunService, ProtectedContentEnvelope, ProviderKind,
};

struct Resolver {
    principal: AuthPrincipal,
    now: OffsetDateTime,
}

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &agql_auth::PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.now)
    }
}

struct AllowAll;

#[async_trait]
impl AiAccessPolicy for AllowAll {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("context_compaction_test", "v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("context_compaction_test", "v1")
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
            mode: crate::AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

pub(super) struct Fixture {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) service: OrmAiContextCompactionService,
    pub(super) lease: AiRunLease,
    pub(super) scope: AiScope,
    pub(super) first_block_id: Uuid,
    #[cfg(not(feature = "sqlite"))]
    pub(super) _server: crate::durable_database::OwnedServer,
}

pub(super) async fn fixture() -> Fixture {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database()
        .await
        .expect("owned database is required for compaction parity");
    let module = AiSchemaModule;
    let migration = database
        .schema()
        .plan_migration_to_entities(
            "context-compaction-test-v1",
            "Context compaction test",
            module.entities(),
        )
        .await
        .expect("AI schema should plan");
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&migration, ApplyOptions::default())
        .await
        .expect("AI schema should apply");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &migration).await;
    crate::orm_runtime_recovery::open_test_epoch(&database).await;

    let now = OffsetDateTime::now_utc();
    let principal = AuthPrincipal::from(
        AuthUser::new("context-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("context-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    let scope = AiScope::new("tenant", "context-tenant").with_tenant_id("context-tenant");
    let session_id = Uuid::new_v4();
    let execution_selection = crate::AiSessionExecutionSelection::new(
        ProviderKind::OpenAi,
        "compaction-test",
        "test-model",
        crate::ModelReasoningEffort::Low,
    )
    .unwrap()
    .encode()
    .unwrap();
    AiSessionRecord::insert(
        &database,
        CreateAiSessionRecordInput {
            execution_selection: Some(execution_selection.clone()),
            id: session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: principal.subject().to_owned(),
            tenant_id: scope.tenant_id.clone(),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            title: "Context compaction".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 6,
            last_activity_at: now.unix_timestamp(),
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("session should insert");
    let mut message_ids = Vec::new();
    let mut first_block_id = Uuid::nil();
    for sequence in 1..=6 {
        let message_id = Uuid::new_v4();
        let block_id = Uuid::new_v4();
        if sequence == 1 {
            first_block_id = block_id;
        }
        let role = if sequence % 2 == 1 {
            "user"
        } else {
            "assistant"
        };
        let preview = serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
            value: serde_json::json!({"text": format!("message {sequence}")}),
        })
        .expect("preview should serialize");
        let content = serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
            value: serde_json::json!({"text": format!("source message {sequence}")}),
        })
        .expect("content should serialize");
        AiMessageRecord::insert(
            &database,
            CreateAiMessageRecordInput {
                id: message_id,
                session_id,
                sequence,
                message_role: role.to_owned(),
                author_principal_kind: (role == "user").then(|| "user".to_owned()),
                author_subject: (role == "user").then(|| principal.subject().to_owned()),
                client_message_id: (role == "user").then(Uuid::new_v4),
                content_hash: (role == "user").then(|| format!("content-{sequence}")),
                run_id: None,
                provider_kind: (role == "assistant").then(|| "open_ai".to_owned()),
                provider_model: (role == "assistant").then(|| "test-model".to_owned()),
                protected_preview: Some(preview),
                block_count: 1,
                completion_state: "complete".to_owned(),
                finalized_at: Some(now.unix_timestamp()),
                content_purged_at: None,
            },
        )
        .await
        .expect("message should insert");
        AiMessageBlockRecord::insert(
            &database,
            CreateAiMessageBlockRecordInput {
                id: block_id,
                message_id,
                block_index: 0,
                block_kind: "text".to_owned(),
                protected_content: content,
                byte_count: 16,
                line_count: 1,
            },
        )
        .await
        .expect("block should insert");
        message_ids.push(message_id);
    }
    AiRunRecord::insert(
        &database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: Some(execution_selection),
            id: Uuid::new_v4(),
            session_id,
            input_message_id: message_ids[5],
            principal_reference: serde_json::to_value(principal.reference())
                .expect("principal reference should serialize"),
            state: AiRunState::Queued.as_str().to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: Some(now.unix_timestamp()),
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .expect("run should insert");
    let clock = Arc::new(FixedClock::new(now));
    let run_service = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
            .expect("run limits should validate"),
    );
    let lease = run_service
        .claim_next("context-worker")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = run_service.start(&lease).await.expect("run should start");
    let service = OrmAiContextCompactionService::new(
        run_service,
        Arc::new(Resolver { principal, now }),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
        clock,
        AiContextCompactionLimits::new(
            4,
            8,
            64 * 1024,
            16 * 1024,
            1_024,
            8,
            2,
            Duration::minutes(5),
        )
        .expect("compaction limits should validate"),
    );
    Fixture {
        database,
        service,
        lease,
        scope,
        first_block_id,
        #[cfg(not(feature = "sqlite"))]
        _server: server,
    }
}

pub(super) fn manifest(
    prepared: &AiPreparedContextCompaction,
    scope: &AiScope,
) -> crate::AiEgressManifest {
    crate::AiEgressManifest {
        provider_profile_id: prepared.provider_profile_id().to_owned(),
        provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
        model: prepared.model_request().model.clone(),
        destination: "context-test-provider".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: scope.clone(),
        session_id: Some(prepared.lease().session_id()),
        run_id: Some(prepared.lease().run_id()),
        sources: prepared.egress_sources().to_vec(),
        estimated_bytes: prepared.estimated_source_bytes(),
        estimated_tokens: prepared.estimated_source_tokens(),
        attachment_count: 0,
        purpose: "context_compaction".to_owned(),
        retention: "provider_policy".to_owned(),
        residency: None,
        policy_version: "context-egress-v1".to_owned(),
        consent_reference: None,
    }
}
