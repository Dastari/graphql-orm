//! Context-compaction model admission before dispatch.

use super::*;

#[tokio::test]
async fn compaction_readmits_the_model_and_rejects_a_replacement_adapter_before_dispatch() {
    for (profile, admitted, dispatched) in [
        ("mock-profile", false, false),
        ("retired-profile", true, false),
        ("mock-profile", true, true),
    ] {
        check_compaction_dispatch(profile, admitted, false, false, dispatched).await;
    }
}

#[tokio::test]
async fn compaction_refuses_a_same_profile_replacement_adapter() {
    check_compaction_dispatch("mock-profile", true, true, false, false).await;
}

#[tokio::test]
async fn compaction_refuses_a_lease_that_expires_during_host_admission() {
    check_compaction_dispatch("mock-profile", true, false, true, false).await;
}

async fn check_compaction_dispatch(
    profile: &str,
    admitted: bool,
    replaces_adapter: bool,
    expires_during_admission: bool,
    dispatched: bool,
) {
    use crate::{AiProvider as _, ModelReasoningEffort, ModelReasoningEffortProfile};
    let mock = MockProvider::new(vec![
        ProviderEvent::ResponseStarted {
            response_id: Some("summary".into()),
        },
        ProviderEvent::TextDelta {
            text: "summary".into(),
        },
        ProviderEvent::Usage {
            input_tokens: 10,
            output_tokens: 3,
            cached_input_tokens: 0,
        },
        ProviderEvent::ResponseCompleted {
            response_id: Some("summary".into()),
        },
    ]);
    let capabilities = mock.capabilities();
    let mock = mock.with_capabilities(crate::ProviderCapabilities {
        reasoning_effort_profiles: vec![
            ModelReasoningEffortProfile::new(
                "mock-model",
                [ModelReasoningEffort::Low],
                ModelReasoningEffort::Low,
            )
            .unwrap(),
        ],
        ..capabilities
    });
    let fixture = fixture_with_provider(mock).await;
    let mut plan = plan(&fixture);
    plan.request.reasoning_effort = ModelReasoningEffort::Low;
    plan.budget.reasoning_effort = ModelReasoningEffort::Low;
    plan.transfers[0].provider_profile_id = profile.to_owned();
    plan.transfers[0].purpose = crate::provider::CONTEXT_COMPACTION_PURPOSE.to_owned();
    let selection = crate::AiSessionExecutionSelection::new(
        plan.provider_kind.clone(),
        profile,
        plan.request.model.as_str(),
        ModelReasoningEffort::Low,
    )
    .unwrap();
    let encoded = selection.encode().unwrap();
    AiSessionRecord::update_by_id(
        &fixture.database,
        &fixture.lease.session_id().0,
        crate::persistence::UpdateAiSessionRecordInput {
            execution_selection: Some(Some(encoded.clone())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiRunRecord::update_by_id(
        &fixture.database,
        &fixture.lease.run_id().0,
        crate::persistence::UpdateAiRunRecordInput {
            execution_selection: Some(Some(encoded)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    let lease = crate::orm_runs::lease_from_record(&run).unwrap();
    let plan = AiProviderCallPlan::new(
        plan.provider_kind,
        plan.request,
        plan.budget,
        plan.transfers,
        plan.correlation_id,
    )
    .expect("pinned compaction plan should validate");
    // Change host admission after constructing the request and before dispatch.
    fixture
        .compaction_admission
        .admitted
        .store(admitted, Ordering::SeqCst);
    if replaces_adapter {
        // Both routes have the same kind, profile, and model. The
        // registered adapter is a different instance from the approved one.
        *fixture.compaction_admission.provider.lock().unwrap() =
            Arc::new(MockProvider::new(vec![]).with_capabilities(fixture.mock.capabilities()));
    }
    let clock = FixedClock::new(OffsetDateTime::now_utc());
    if expires_during_admission {
        *fixture
            .compaction_admission
            .expire_during_admission
            .lock()
            .unwrap() = Some(clock.clone());
    }
    let executor = AiProviderCallExecutor::new(
        fixture.runtime.clone(),
        fixture.budget_service.clone(),
        fixture.audit.clone(),
        Arc::new(TestUsageAccounting),
        Arc::new(clock.clone()),
        AiProviderCallLimits::new(64, 8192, 65536).unwrap(),
    )
    .with_context_compaction_selection_reader(Arc::new(CompactionSelectionReader {
        selection,
        durable: crate::OrmAiRunExecutionSelectionReader::new(
            fixture.database.clone(),
            Arc::new(Resolver(fixture.principal.clone())),
            Arc::new(AllowAccess),
            Arc::new(clock),
        ),
    }));
    let result = executor.execute(&lease, plan).await;
    if dispatched {
        result.expect("the admitted profile and model should dispatch");
    } else {
        assert!(matches!(result, Err(AiError::PreTransportProviderFailed)));
    }
    assert_eq!(fixture.mock.request_count(), u64::from(dispatched));
}
