use std::sync::Arc;

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::test_support::{fixture, manifest};
use super::validation::compaction_block_content;
use crate::persistence::{
    AiContextCheckpointRecord, AiMessageBlockRecord, AiMessageRecord,
    CreateAiMessageBlockRecordInput,
};
use crate::{
    AiError, AiProviderCallResult, AiScope, DataClassification, ModelContinuationMode,
    ModelInputBlock, ModelRequest, ProtectedContentEnvelope, ProviderKind,
};

/// A summary outlives the access of whoever could read a referenced
/// entity. Whatever a reference block holds, only its handle may reach
/// the summarizer.
#[test]
fn entity_reference_blocks_reach_the_summarizer_as_handles_only() {
    let handle = serde_json::json!({"reference": {"kind": "record", "id": "r-1"}});
    assert_eq!(
        compaction_block_content(crate::AI_ENTITY_REFERENCE_BLOCK_KIND, handle.clone()).unwrap(),
        handle
    );
    // Even a stored block that carried a resolved payload contributes
    // the handle alone.
    let with_payload = serde_json::json!({
        "reference": {"kind": "record", "id": "r-1", "label": "private label"},
        "status": "resolved",
        "data": {"salary": 1}
    });
    let prompt =
        compaction_block_content(crate::AI_ENTITY_REFERENCE_BLOCK_KIND, with_payload).unwrap();
    assert_eq!(prompt, handle);
    assert!(!prompt.to_string().contains("salary"));
    assert!(!prompt.to_string().contains("private label"));
    // A malformed reference block stops compaction instead of leaking.
    assert!(matches!(
        compaction_block_content(
            crate::AI_ENTITY_REFERENCE_BLOCK_KIND,
            serde_json::json!({"data": {"salary": 1}})
        ),
        Err(AiError::Conflict)
    ));
    // Other blocks are untouched.
    let text = serde_json::json!({"text": "hello"});
    assert_eq!(
        compaction_block_content("text", text.clone()).unwrap(),
        text
    );
}

/// End to end: a real compaction over a session whose first user message
/// carries an entity reference, run after the user lost access to the
/// referenced entity. Neither the summarizer's prompt, the stored
/// checkpoint, the loaded summary nor the next prompt holds what the
/// reference resolved to earlier.
///
/// The reference block is inserted in the exact stored form the send path
/// writes (`stored_handle_content`); `tests/entity_references.rs` proves
/// the send path stores nothing else.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_compaction_after_revocation_carries_reference_handles_only() {
    const PAYLOAD: &str = "payload readable before revocation";
    struct Hook(Arc<std::sync::atomic::AtomicBool>);
    #[async_trait]
    impl crate::AiEntityReferenceResolver for Hook {
        async fn resolve(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _reference: &crate::AiEntityReferenceInput,
        ) -> Result<Option<crate::AiResolvedEntityReference>, AiError> {
            Ok(self.0.load(std::sync::atomic::Ordering::SeqCst).then(|| {
                crate::AiResolvedEntityReference::new(serde_json::json!({"note": PAYLOAD}))
            }))
        }
    }
    let fixture = fixture().await;
    let access = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let registry =
        crate::AiEntityReferenceRegistry::new(["record"], Arc::new(Hook(access.clone())))
            .expect("registry should validate");
    let reference = crate::AiEntityReferenceInput {
        kind: "record".to_owned(),
        id: "r-compacted".to_owned(),
    };
    let principal = AuthPrincipal::from(
        AuthUser::new("context-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    );

    // Message one carries the reference, stored as a handle block.
    let first_block = AiMessageBlockRecord::find_by_id(&fixture.database, &fixture.first_block_id)
        .await
        .expect("block lookup should succeed")
        .expect("first block should exist");
    let message_id = first_block.message_id;
    let handle = serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
        value: crate::entity_references::stored_handle_content(&reference),
    })
    .expect("handle should serialize");
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
                    id: Uuid::new_v4(),
                    message_id,
                    block_index: 1,
                    block_kind: crate::AI_ENTITY_REFERENCE_BLOCK_KIND.to_owned(),
                    protected_content: handle,
                    byte_count: 48,
                    line_count: 1,
                })
                .await
                .map_err(OrmPublicError::from)?;
                tx.update_by_id::<AiMessageRecord>(
                    &message_id,
                    crate::persistence::UpdateAiMessageRecordInput {
                        block_count: Some(2),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("reference block should attach");

    // Before revocation a turn resolves the reference to the payload.
    let before = registry
        .resolve_for_use(&principal, &fixture.scope, std::slice::from_ref(&reference))
        .await;
    assert!(before[0].view_content().to_string().contains(PAYLOAD));

    // Access is revoked, then the session is compacted.
    access.store(false, std::sync::atomic::Ordering::SeqCst);
    let prepared = fixture
        .service
        .prepare(&fixture.lease, ProviderKind::OpenAi, "test-model", 2, 128)
        .await
        .expect("compaction should prepare");
    let sources = prepared.egress_sources();
    assert_eq!(sources.len(), 3);
    assert_eq!(
        sources
            .iter()
            .filter(|source| source.classification == DataClassification::Confidential)
            .count(),
        1,
    );
    assert_eq!(
        sources
            .iter()
            .filter(|source| source.classification == DataClassification::Restricted)
            .count(),
        2,
    );
    let summarizer_prompt =
        serde_json::to_string(prepared.model_request()).expect("request serializes");
    assert!(
        summarizer_prompt.contains("r-compacted"),
        "the handle is kept"
    );
    assert!(!summarizer_prompt.contains(PAYLOAD));
    assert!(!summarizer_prompt.contains("\"data\""));
    let result = AiProviderCallResult::test_context_compaction_result(
        prepared.lease(),
        ProviderKind::OpenAi,
        prepared.model_request().clone(),
        manifest(&prepared, &fixture.scope),
        "The user asked about record r-compacted.",
    );
    let persisted = fixture
        .service
        .persist(prepared, &result)
        .await
        .expect("checkpoint should persist");
    let stored = AiContextCheckpointRecord::query(fixture.database.pool())
        .limit(10)
        .fetch_all()
        .await
        .expect("checkpoints should load");
    assert_eq!(stored.len(), 1);
    assert!(
        !serde_json::to_string(&stored)
            .expect("checkpoint serializes")
            .contains(PAYLOAD)
    );
    let loaded = fixture
        .service
        .load_latest(persisted.lease())
        .await
        .expect("checkpoint should load")
        .expect("checkpoint should exist");
    assert!(!loaded.summary().contains(PAYLOAD));

    // The next request carries the summary and the reference as a
    // handle. Dispatch resolves it for the current principal: the marker,
    // since access is gone.
    let next = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec![loaded.summary().to_owned()],
        input: vec![registry.model_input_block(&reference)],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    };
    let dispatch =
        crate::ModelDispatchRequest::resolve(Some(&registry), &principal, &fixture.scope, next)
            .await;
    let ModelInputBlock::Json { value } = &dispatch.request().input[0] else {
        panic!("expected a JSON block");
    };
    let next_prompt = format!(
        "{}{}",
        dispatch.request().instructions.join("\n"),
        dispatch.references().wire_json(value)
    );
    assert!(!next_prompt.contains(PAYLOAD));
    assert!(next_prompt.contains(r#""status":"unavailable""#));
    assert!(next_prompt.contains("r-compacted"));
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_compaction_refuses_a_provider_or_model_other_than_the_session_pin() {
    let fixture = fixture().await;
    for (provider, model) in [
        (ProviderKind::Anthropic, "test-model"),
        (ProviderKind::OpenAi, "other-model"),
    ] {
        assert!(matches!(
            fixture
                .service
                .prepare(&fixture.lease, provider, model, 2, 128)
                .await,
            Err(AiError::Conflict)
        ));
    }
    fixture
        .service
        .prepare(&fixture.lease, ProviderKind::OpenAi, "test-model", 2, 128)
        .await
        .expect("a mismatched request must not consume the lease");
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_exact_compaction_chains_and_loads_without_debug_disclosure() {
    let fixture = fixture().await;
    let prepared = fixture
        .service
        .prepare(&fixture.lease, ProviderKind::OpenAi, "test-model", 2, 128)
        .await
        .expect("first compaction should prepare");
    let prepared_debug = format!("{prepared:?}");
    assert!(!prepared_debug.contains("source message"));
    let result = AiProviderCallResult::test_context_compaction_result(
        prepared.lease(),
        ProviderKind::OpenAi,
        prepared.model_request().clone(),
        manifest(&prepared, &fixture.scope),
        "Summary of messages one and two.",
    );
    let persisted = fixture
        .service
        .persist(prepared, &result)
        .await
        .expect("first checkpoint should persist");
    assert_eq!(persisted.through_sequence(), 2);
    assert_eq!(persisted.token_estimate(), 20);
    let loaded = fixture
        .service
        .load_latest(persisted.lease())
        .await
        .expect("checkpoint should load")
        .expect("checkpoint should exist");
    assert_eq!(loaded.summary(), "Summary of messages one and two.");
    assert_eq!(loaded.source_messages().len(), 2);
    assert!(loaded.parent_checkpoint_id().is_none());
    assert!(!format!("{loaded:?}").contains("Summary of messages"));

    let first_checkpoint_id = loaded.checkpoint_id();
    let prepared = fixture
        .service
        .prepare(loaded.lease(), ProviderKind::OpenAi, "test-model", 4, 128)
        .await
        .expect("chained compaction should prepare");
    assert_eq!(prepared.egress_sources().len(), 3);
    let result = AiProviderCallResult::test_context_compaction_result(
        prepared.lease(),
        ProviderKind::OpenAi,
        prepared.model_request().clone(),
        manifest(&prepared, &fixture.scope),
        "Summary through message four.",
    );
    let persisted = fixture
        .service
        .persist(prepared, &result)
        .await
        .expect("chained checkpoint should persist");
    let loaded = fixture
        .service
        .load_latest(persisted.lease())
        .await
        .expect("latest checkpoint should load")
        .expect("latest checkpoint should exist");
    assert_eq!(loaded.through_sequence(), 4);
    assert_eq!(loaded.parent_checkpoint_id(), Some(first_checkpoint_id));
    assert_eq!(loaded.source_messages().len(), 2);

    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                if tx
                    .delete_by_id::<AiContextCheckpointRecord>(&first_checkpoint_id)
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("parent checkpoint should delete");
    assert!(matches!(
        fixture.service.load_latest(loaded.lease()).await,
        Err(AiError::PersistenceFailed)
    ));
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_changed_sources_and_inexact_egress_fail_closed() {
    let fixture = fixture().await;
    let prepared = fixture
        .service
        .prepare(&fixture.lease, ProviderKind::OpenAi, "test-model", 2, 128)
        .await
        .expect("compaction should prepare");
    let mut wrong_manifest = manifest(&prepared, &fixture.scope);
    wrong_manifest.sources.pop();
    let renewed_lease = prepared.lease().clone();
    let wrong_result = AiProviderCallResult::test_context_compaction_result(
        prepared.lease(),
        ProviderKind::OpenAi,
        prepared.model_request().clone(),
        wrong_manifest,
        "Should not persist.",
    );
    assert!(matches!(
        fixture.service.persist(prepared, &wrong_result).await,
        Err(AiError::Conflict)
    ));

    let prepared = fixture
        .service
        .prepare(&renewed_lease, ProviderKind::OpenAi, "test-model", 2, 128)
        .await
        .expect("second compaction should prepare");
    let result = AiProviderCallResult::test_context_compaction_result(
        prepared.lease(),
        ProviderKind::OpenAi,
        prepared.model_request().clone(),
        manifest(&prepared, &fixture.scope),
        "Stale source should not persist.",
    );
    let first_block_id = fixture.first_block_id;
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                if tx
                    .delete_by_id::<AiMessageBlockRecord>(&first_block_id)
                    .await
                    .map_err(OrmPublicError::from)?
                {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("source block should delete");
    assert!(matches!(
        fixture.service.persist(prepared, &result).await,
        Err(AiError::Conflict)
    ));
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_current_access_denial_prevents_source_opening() {
    let mut fixture = fixture().await;
    fixture.service.access_policy = Arc::new(crate::DenyAllAiAccessPolicy);
    assert!(matches!(
        fixture
            .service
            .prepare(&fixture.lease, ProviderKind::OpenAi, "test-model", 2, 128,)
            .await,
        Err(AiError::Forbidden)
    ));
}
