//! Shared fixtures for the OpenAI background-response tests.

use super::*;

#[cfg(feature = "provider-openai-core")]
pub(super) fn background_plan(fixture: &Fixture) -> AiProviderCallPlan {
    let request = ModelRequest {
        model: "mock-model".to_owned(),
        instructions: vec!["Return a bounded background test response".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "hello in the background".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(100),
    };
    let budget = AiBudgetReservationRequest {
        scope: fixture.scope.clone(),
        session_id: fixture.lease.session_id(),
        run_id: fixture.lease.run_id(),
        attempt_id: fixture.lease.attempt_id(),
        lease_generation: fixture.lease.lease_generation(),
        provider_kind: ProviderKind::OpenAi,
        model: request.model.clone(),
        reasoning_effort: request.reasoning_effort,
        pricing_policy_version: "test-pricing-v1".to_owned(),
        estimate: AiBudgetAmounts {
            input_tokens: 100,
            output_tokens: 100,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 100,
            runs: 1,
        },
        idempotency_key: format!("provider-background:{}:1", fixture.lease.attempt_id()),
        expires_at: OffsetDateTime::now_utc() + Duration::minutes(2),
    };
    let manifest = AiEgressManifest {
        provider_profile_id: "mock-profile".to_owned(),
        provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
        model: request.model.clone(),
        destination: "local-mock".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability: AiEgressCapability::ModelInference,
        scope: fixture.scope.clone(),
        session_id: Some(fixture.lease.session_id()),
        run_id: Some(fixture.lease.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "message_block".to_owned(),
            reference: "background-test-source".to_owned(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test_background_inference".to_owned(),
        retention: AI_EGRESS_RETENTION_PROVIDER_RESPONSE.to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    };
    AiProviderCallPlan::new(
        ProviderKind::OpenAi,
        request,
        budget,
        vec![manifest],
        "provider-background-test",
    )
    .expect("background provider plan should validate")
}

#[cfg(feature = "provider-openai-core")]
pub(super) struct BackgroundReconciliationFixture {
    pub(super) fixture: Fixture,
    pub(super) accepted: AiOpenAiBackgroundSubmission,
    pub(super) clock: FixedClock,
    pub(super) service: OrmAiOpenAiBackgroundReconciliationService,
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
) -> BackgroundReconciliationFixture {
    background_reconciliation_fixture_with_access(windows, limits, Arc::new(AllowAccess)).await
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture_with_access(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    access_policy: Arc<dyn AiAccessPolicy>,
) -> BackgroundReconciliationFixture {
    background_reconciliation_fixture_with_observation(
        windows,
        limits,
        access_policy,
        ProviderBackgroundObservation::new(ProviderBackgroundStatus::Queued, Vec::new(), None)
            .expect("queued observation should validate"),
    )
    .await
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture_with_observation(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    access_policy: Arc<dyn AiAccessPolicy>,
    observation: ProviderBackgroundObservation,
) -> BackgroundReconciliationFixture {
    let provider_created_at = OffsetDateTime::now_utc().unix_timestamp();
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            streaming: true,
            structured_output: true,
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission(
            "resp_background_reconciliation_1",
            "queued",
            provider_created_at,
        )
        .with_background_observation(observation);
    background_reconciliation_fixture_with_mock(windows, limits, access_policy, mock).await
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn background_reconciliation_fixture_with_retrieval_failure(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    failure: MockBackgroundRetrievalFailure,
) -> BackgroundReconciliationFixture {
    let provider_created_at = OffsetDateTime::now_utc().unix_timestamp();
    let mock = MockProvider::new(Vec::new())
        .with_kind(ProviderKind::OpenAi)
        .with_capabilities(ProviderCapabilities {
            streaming: true,
            structured_output: true,
            background: true,
            provider_retained_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        })
        .with_background_submission(
            "resp_background_reconciliation_1",
            "queued",
            provider_created_at,
        )
        .with_background_retrieval_failure(failure);
    background_reconciliation_fixture_with_mock(windows, limits, Arc::new(AllowAccess), mock).await
}

#[cfg(feature = "provider-openai-core")]
async fn background_reconciliation_fixture_with_mock(
    windows: AiOpenAiBackgroundReconciliationWindows,
    limits: AiOpenAiBackgroundReconciliationLimits,
    access_policy: Arc<dyn AiAccessPolicy>,
    mock: MockProvider,
) -> BackgroundReconciliationFixture {
    let fixture = fixture_with_provider_and_access(mock, access_policy).await;
    let submission_service = OrmAiOpenAiBackgroundSubmissionService::new(
        fixture.run_service.clone(),
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(SystemClock),
    )
    .with_reconciliation_windows(windows);
    let accepted = submission_service
        .submit(&fixture.lease, background_plan(&fixture))
        .await
        .expect("background submission should be accepted");
    let submission = AiProviderBackgroundSubmissionRecord::find_by_id(
        &fixture.database,
        &accepted.submission_id(),
    )
    .await
    .expect("submission lookup should succeed")
    .expect("accepted submission should exist");
    let now = OffsetDateTime::from_unix_timestamp(
        submission
            .submitted_at
            .expect("accepted submission should record local time"),
    )
    .expect("accepted submission time should be valid");
    let clock = FixedClock::new(now);
    let service = OrmAiOpenAiBackgroundReconciliationService::new(
        fixture.database.clone(),
        Arc::new(clock.clone()),
        limits,
    )
    .with_entity_fallback(crate::AiTrustedWorkerEntityFallback::AllowRepository);
    BackgroundReconciliationFixture {
        fixture,
        accepted,
        clock,
        service,
    }
}

#[cfg(feature = "provider-openai-core")]
pub(super) async fn insert_background_receipt(
    test: &BackgroundReconciliationFixture,
    provider_profile_id: &str,
    provider_event_id: &str,
    provider_event_kind: &str,
    provider_response_id: &str,
) -> AiProviderWebhookReceiptRecordKey {
    let (receipt_key, id) =
        crate::providers::webhook_receipt_identity(provider_profile_id, provider_event_id);
    let key = AiProviderWebhookReceiptRecordKey {
        id,
        provider_kind: "openai".to_owned(),
    };
    let create_key = key.clone();
    let provider_profile_id = provider_profile_id.to_owned();
    let provider_event_id = provider_event_id.to_owned();
    let provider_event_kind = provider_event_kind.to_owned();
    let provider_response_id = provider_response_id.to_owned();
    let now = test.clock.now().unix_timestamp();
    // Intake writes receipts through the worker grant; the service's
    // public handle deliberately does not carry it.
    crate::orm_webhooks::with_provider_webhook_receipt_policy(
        test.service.database().clone(),
        crate::AiTrustedWorkerEntityFallback::Deny,
    )
    .transaction(TransactionMode::StateMachine, move |tx| {
        Box::pin(async move {
            tx.insert::<AiProviderWebhookReceiptRecord>(CreateAiProviderWebhookReceiptRecordInput {
                id: create_key.id,
                receipt_key,
                provider_kind: create_key.provider_kind,
                provider_profile_id,
                provider_event_id,
                provider_event_kind,
                provider_created_at: now,
                provider_response_id: Some(provider_response_id),
                run_id: None,
                attempt_id: None,
                signature_verified: true,
                state: "pending_reconciliation".to_owned(),
                safe_error_code: None,
                received_at: now,
                processed_at: None,
            })
            .await
            .map(|_| ())
            .map_err(OrmPublicError::from)
        })
    })
    .await
    .expect("verified background receipt should insert");
    key
}
