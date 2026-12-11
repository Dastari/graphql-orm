use std::sync::Arc;

use agql_auth::{AuthPrincipal, FixedClock};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use time::Duration;

use crate::persistence::AiProposalRecord;
use crate::{
    AiDataSourceRef, AiError, AiProposalAppliedOutcome, AiProposalDraft, AiProposalOutcomeRecorder,
    AiProposalReviewDecision, AiProposalService, AiProposalTypeId, AiSourceTrust,
    DataClassification, ReviewAiProposalInput,
};

use super::OrmAiProposalService;
use super::tests_support::{
    AllowProposals, Protection, Resolver, fixture, refused_request_principals, seed_running,
};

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
