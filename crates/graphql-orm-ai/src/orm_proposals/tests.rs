use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use graphql_orm::prelude::{Database, SqliteBackend};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::OrmAiProposalService;
use crate::persistence::{
    AiProposalRecord, AiRunRecord, AiSessionRecord, CreateAiRunRecordInput,
    CreateAiSessionRecordInput,
};
use crate::{
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiDataSourceRef, AiError,
    AiProposalAccessPolicy, AiProposalAction, AiProposalAppliedOutcome, AiProposalCatalog,
    AiProposalDraft, AiProposalOutcomeRecorder, AiProposalReviewDecision, AiProposalService,
    AiProposalTypeDescriptor, AiProposalTypeId, AiRunId, AiRunLease, AiRunServiceLimits, AiScope,
    AiSessionId, AiSourceTrust, DataClassification, OrmAiRunService, ReviewAiProposalInput,
};

#[derive(Clone)]
struct Resolver {
    principal: AuthPrincipal,
    now: OffsetDateTime,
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

struct AllowProposals;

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

struct Protection(AiScope);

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

struct Fixture {
    database: Database<SqliteBackend>,
    run_service: OrmAiRunService,
    proposal_service: OrmAiProposalService,
    catalog: Arc<AiProposalCatalog>,
    principal: AuthPrincipal,
    scope: AiScope,
    now: OffsetDateTime,
}

async fn fixture() -> Fixture {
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
    let principal = AuthPrincipal::User(AuthUser {
        user_id: "proposal-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec![],
        scopes: vec![],
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("tenant-proposal".to_owned()),
            ..AccessTokenMetadata::default()
        },
    });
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

async fn seed_running(fixture: &Fixture) -> AiRunLease {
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

#[tokio::test]
async fn proposal_is_fenced_protected_reviewed_and_linked_after_domain_commit() {
    let fixture = fixture().await;
    let running = seed_running(&fixture).await;
    let source = AiDataSourceRef {
        kind: "record".to_owned(),
        reference: "record-54".to_owned(),
        classification: DataClassification::Confidential,
        trust: AiSourceTrust::ResolverResult,
    };
    let proposal_type =
        AiProposalTypeId::parse("application.summary.v1").expect("proposal type should parse");
    let validated = fixture
        .catalog
        .validate(AiProposalDraft {
            proposal_type,
            session_id: running.session_id(),
            run_id: running.run_id(),
            scope: fixture.scope.clone(),
            payload: serde_json::json!({"summary": "Initial suggestion"}),
            sources: vec![source],
            item_count: 1,
        })
        .expect("proposal should validate");
    let persisted = fixture
        .proposal_service
        .persist_validated(&running, validated, Some(fixture.now + Duration::days(7)))
        .await
        .expect("proposal should persist through the current fence");
    assert!(matches!(
        fixture.run_service.heartbeat(&running).await,
        Err(AiError::Conflict)
    ));

    let view = fixture
        .proposal_service
        .proposal(&fixture.principal, persisted.proposal_id())
        .await
        .expect("proposal read should succeed")
        .expect("proposal should be visible");
    assert_eq!(view.state, "pending_review");
    assert_eq!(view.payload.0["summary"], "Initial suggestion");
    let reviewed = fixture
        .proposal_service
        .review_proposal(
            &fixture.principal,
            ReviewAiProposalInput {
                id: view.id,
                decision: AiProposalReviewDecision::AcceptEdited,
                edited_payload: Some(async_graphql::Json(
                    serde_json::json!({"summary": "Human edited suggestion"}),
                )),
                edited_item_count: Some(1),
                expected_version: view.row_version,
            },
        )
        .await
        .expect("schema-valid human edit should be accepted");
    assert_eq!(reviewed.state, "accepted_edited");
    assert_eq!(reviewed.payload.0["summary"], "Human edited suggestion");
    assert!(matches!(
        fixture
            .proposal_service
            .review_proposal(
                &fixture.principal,
                ReviewAiProposalInput {
                    id: view.id,
                    decision: AiProposalReviewDecision::Reject,
                    edited_payload: None,
                    edited_item_count: None,
                    expected_version: view.row_version,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));
    fixture
        .proposal_service
        .record_applied_outcome(
            &fixture.principal,
            AiProposalAppliedOutcome {
                proposal_id: persisted.proposal_id(),
                resource_type: "record".to_owned(),
                resource_id: "resource-54".to_owned(),
                application_audit_ref: "audit-ordinary-mutation-1".to_owned(),
                applied_by_subject: fixture.principal.subject().to_owned(),
            },
        )
        .await
        .expect("already-committed ordinary mutation should link");
    let applied = fixture
        .proposal_service
        .proposal(&fixture.principal, persisted.proposal_id())
        .await
        .expect("applied proposal read should succeed")
        .expect("applied proposal should remain visible");
    assert_eq!(applied.state, "applied");
    assert_eq!(
        applied.application_audit_ref.as_deref(),
        Some("audit-ordinary-mutation-1")
    );

    let page = KeysetConnectionInput {
        first: Some(10),
        ..Default::default()
    }
    .validate(10, 100)
    .expect("proposal page should validate");
    let connection = fixture
        .proposal_service
        .proposals(&fixture.principal, running.session_id(), page)
        .await
        .expect("proposal connection should load");
    assert_eq!(connection.edges.len(), 1);
}

#[tokio::test]
async fn proposals_are_confined_to_the_principal_tenant_claim() {
    let fixture = fixture().await;
    let running = seed_running(&fixture).await;
    let validated = fixture
        .catalog
        .validate(AiProposalDraft {
            proposal_type: AiProposalTypeId::parse("application.summary.v1")
                .expect("proposal type should parse"),
            session_id: running.session_id(),
            run_id: running.run_id(),
            scope: fixture.scope.clone(),
            payload: serde_json::json!({"summary": "Initial suggestion"}),
            sources: vec![AiDataSourceRef {
                kind: "record".to_owned(),
                reference: "record-54".to_owned(),
                classification: DataClassification::Confidential,
                trust: AiSourceTrust::ResolverResult,
            }],
            item_count: 1,
        })
        .expect("proposal should validate");
    let persisted = fixture
        .proposal_service
        .persist_validated(&running, validated, Some(fixture.now + Duration::days(7)))
        .await
        .expect("proposal should persist through the current fence");
    let view = fixture
        .proposal_service
        .proposal(&fixture.principal, persisted.proposal_id())
        .await
        .unwrap()
        .expect("the same-tenant principal should see the proposal");
    let AuthPrincipal::User(mut other) = fixture.principal.clone() else {
        unreachable!("proposal fixture principal is a user session")
    };
    other.token_claims.tenant_id = Some("tenant-other".to_owned());
    let other = AuthPrincipal::User(other);
    // The host access policy allows everything; only the crate-level
    // tenant predicate separates the two principals.
    let other_service = OrmAiProposalService::new(
        fixture.database.clone(),
        fixture.run_service.clone(),
        Arc::new(Resolver {
            principal: other.clone(),
            now: fixture.now,
        }),
        Arc::new(AllowProposals),
        Arc::new(Protection(fixture.scope.clone())),
        Arc::new(crate::DatabaseManagedContentProtector),
        fixture.catalog.clone(),
        Arc::new(FixedClock::new(fixture.now)),
    );
    assert!(
        other_service
            .proposal(&other, persisted.proposal_id())
            .await
            .unwrap()
            .is_none()
    );
    let page = KeysetConnectionInput {
        first: Some(10),
        ..Default::default()
    }
    .validate(10, 100)
    .unwrap();
    let error = other_service
        .proposals(&other, running.session_id(), page)
        .await
        .expect_err("another tenant must not list proposals");
    assert!(matches!(error, AiError::NotFound), "{error:?}");
    let error = other_service
        .review_proposal(
            &other,
            ReviewAiProposalInput {
                id: view.id,
                decision: AiProposalReviewDecision::Accept,
                edited_payload: None,
                edited_item_count: None,
                expected_version: view.row_version,
            },
        )
        .await
        .expect_err("another tenant must not review");
    assert!(matches!(error, AiError::NotFound), "{error:?}");
    let unchanged = AiProposalRecord::find_by_id(&fixture.database, &view.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.state, "pending_review");
    assert_eq!(unchanged.row_version, view.row_version);
}

fn refused_request_principals(principal: &AuthPrincipal) -> [AuthPrincipal; 2] {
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

#[tokio::test]
async fn delegated_request_principal_cannot_review_read_or_link_a_proposal() {
    let fixture = fixture().await;
    let running = seed_running(&fixture).await;
    let validated = fixture
        .catalog
        .validate(AiProposalDraft {
            proposal_type: AiProposalTypeId::parse("application.summary.v1")
                .expect("proposal type should parse"),
            session_id: running.session_id(),
            run_id: running.run_id(),
            scope: fixture.scope.clone(),
            payload: serde_json::json!({"summary": "Initial suggestion"}),
            sources: vec![AiDataSourceRef {
                kind: "record".to_owned(),
                reference: "record-54".to_owned(),
                classification: DataClassification::Confidential,
                trust: AiSourceTrust::ResolverResult,
            }],
            item_count: 1,
        })
        .expect("proposal should validate");
    let persisted = fixture
        .proposal_service
        .persist_validated(&running, validated, Some(fixture.now + Duration::days(7)))
        .await
        .expect("proposal should persist through the current fence");
    let view = fixture
        .proposal_service
        .proposal(&fixture.principal, persisted.proposal_id())
        .await
        .unwrap()
        .expect("the owner should see the proposal");
    let page = || {
        KeysetConnectionInput {
            first: Some(10),
            ..Default::default()
        }
        .validate(10, 100)
        .unwrap()
    };
    for refused in refused_request_principals(&fixture.principal) {
        for decision in [
            AiProposalReviewDecision::Accept,
            AiProposalReviewDecision::Reject,
        ] {
            let error = fixture
                .proposal_service
                .review_proposal(
                    &refused,
                    ReviewAiProposalInput {
                        id: view.id,
                        decision,
                        edited_payload: None,
                        edited_item_count: None,
                        expected_version: view.row_version,
                    },
                )
                .await
                .expect_err("a delegated or sessionless credential must not review");
            assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
        }
        let error = fixture
            .proposal_service
            .proposal(&refused, persisted.proposal_id())
            .await
            .expect_err("a delegated or sessionless credential must not read a proposal");
        assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
        let error = fixture
            .proposal_service
            .proposals(&refused, running.session_id(), page())
            .await
            .expect_err("a delegated or sessionless credential must not list proposals");
        assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
    }
    let unchanged = fixture
        .proposal_service
        .proposal(&fixture.principal, persisted.proposal_id())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.state, "pending_review");
    assert_eq!(unchanged.row_version, view.row_version);

    fixture
        .proposal_service
        .review_proposal(
            &fixture.principal,
            ReviewAiProposalInput {
                id: view.id,
                decision: AiProposalReviewDecision::Accept,
                edited_payload: None,
                edited_item_count: None,
                expected_version: view.row_version,
            },
        )
        .await
        .expect("the owner should accept");
    for refused in refused_request_principals(&fixture.principal) {
        let error = fixture
            .proposal_service
            .record_applied_outcome(
                &refused,
                AiProposalAppliedOutcome {
                    proposal_id: persisted.proposal_id(),
                    resource_type: "record".to_owned(),
                    resource_id: "resource-54".to_owned(),
                    application_audit_ref: "audit-ordinary-mutation-1".to_owned(),
                    applied_by_subject: fixture.principal.subject().to_owned(),
                },
            )
            .await
            .expect_err("a delegated or sessionless credential must not link an outcome");
        assert!(matches!(error, AiError::ReauthorizationFailed), "{error:?}");
    }
    let accepted = fixture
        .proposal_service
        .proposal(&fixture.principal, persisted.proposal_id())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(accepted.state, "accepted");
}
