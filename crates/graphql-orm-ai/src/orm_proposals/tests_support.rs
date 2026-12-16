use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::prelude::{Database, SqliteBackend};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::persistence::{
    AiRunRecord, AiSessionRecord, CreateAiRunRecordInput, CreateAiSessionRecordInput,
};
use crate::{
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiError, AiProposalAccessPolicy,
    AiProposalAction, AiProposalCatalog, AiProposalTypeDescriptor, AiRunId, AiRunLease,
    AiRunServiceLimits, AiScope, AiSessionId, OrmAiRunService,
};

use super::OrmAiProposalService;

#[derive(Clone)]
pub(super) struct Resolver {
    pub(super) principal: AuthPrincipal,
    pub(super) now: OffsetDateTime,
}

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.now)
    }
}

pub(super) struct AllowProposals;

#[async_trait]
impl AiProposalAccessPolicy for AllowProposals {
    async fn can_access_proposal(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _session_id: AiSessionId,
        _action: AiProposalAction,
    ) -> bool {
        true
    }
}

pub(super) struct Protection(pub(super) AiScope);

#[async_trait]
impl AiContentProtectionPolicyResolver for Protection {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        if scope != &self.0 {
            return Err(AiError::Forbidden);
        }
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
    pub(super) database: Database<SqliteBackend>,
    pub(super) run_service: OrmAiRunService,
    pub(super) proposal_service: OrmAiProposalService,
    pub(super) catalog: Arc<AiProposalCatalog>,
    pub(super) principal: AuthPrincipal,
    pub(super) scope: AiScope,
    pub(super) now: OffsetDateTime,
}

pub(super) async fn fixture() -> Fixture {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-proposal-test-v1",
            "AI proposal lifecycle test",
            module.entities(),
        )
        .await
        .expect("AI proposal schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI proposal schema should apply to in-memory SQLite");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed test timestamp should be valid");
    let principal = AuthPrincipal::from(
        AuthUser::new("proposal-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-proposal".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    let scope = AiScope::new("tenant", "tenant-proposal").with_tenant_id("tenant-proposal");
    let run_limits = AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8)
        .expect("test run limits should validate");
    let clock = Arc::new(FixedClock::new(now));
    let run_service = OrmAiRunService::new(database.clone(), clock.clone(), run_limits);
    let schema = serde_json::json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {"summary": {"type": "string"}},
        "required": ["summary"],
        "additionalProperties": false
    });
    let descriptor = AiProposalTypeDescriptor::new("application.summary.v1", "1", schema)
        .expect("proposal descriptor should validate")
        .with_required_source_kinds(vec!["record".to_owned()]);
    let mut catalog = AiProposalCatalog::new();
    catalog
        .register(descriptor)
        .expect("proposal descriptor should register");
    let catalog = Arc::new(catalog);
    let proposal_service = OrmAiProposalService::new(
        database.clone(),
        run_service.clone(),
        Arc::new(Resolver {
            principal: principal.clone(),
            now,
        }),
        Arc::new(AllowProposals),
        Arc::new(Protection(scope.clone())),
        Arc::new(crate::DatabaseManagedContentProtector),
        catalog.clone(),
        clock,
    );
    Fixture {
        database,
        run_service,
        proposal_service,
        catalog,
        principal,
        scope,
        now,
    }
}

pub(super) async fn seed_running(fixture: &Fixture) -> AiRunLease {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    AiSessionRecord::insert(
        &fixture.database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id.0,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            tenant_id: fixture.scope.tenant_id.clone(),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            title: "Proposal test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: fixture.now.unix_timestamp(),
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("test session should seed");
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id.0,
            session_id: session_id.0,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(fixture.principal.reference())
                .expect("principal reference should serialize"),
            state: "queued".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: Some(fixture.now.unix_timestamp()),
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .expect("test run should seed");
    let lease = fixture
        .run_service
        .claim_next("proposal-worker")
        .await
        .expect("claim should succeed")
        .expect("test run should be claimable");
    fixture
        .run_service
        .start(&lease)
        .await
        .expect("test run should start")
}

pub(super) fn refused_request_principals(principal: &AuthPrincipal) -> [AuthPrincipal; 2] {
    let AuthPrincipal::User(user) = principal.clone() else {
        unreachable!("proposal fixture principal is a user session")
    };
    let mut delegated = user.clone();
    delegated.token_claims.grant_kind =
        Some(agql_auth::AccessTokenGrantKind::SessionBoundDelegation);
    delegated.token_claims.actor = Some(agql_auth::ActorIdentity {
        sub: "ai-coordinator".to_owned(),
        amr: vec!["service".to_owned()],
    });
    delegated.token_claims.resource_type = Some("graphql_operation".to_owned());
    delegated.token_claims.resource_id = Some("records_count".to_owned());
    delegated.token_claims.operation = Some(agql_auth::ExactOperationBinding::new(
        "RecordsCount",
        "sha256:reviewed-document",
    ));
    let mut sessionless = user;
    sessionless.token_claims.grant_kind = Some(agql_auth::AccessTokenGrantKind::Sessionless);
    [
        AuthPrincipal::User(delegated),
        AuthPrincipal::User(sessionless),
    ]
}
