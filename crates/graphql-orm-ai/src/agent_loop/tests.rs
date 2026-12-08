use super::AiAgentContinuation;
use crate::{
    AiEgressManifest, AiError, ModelContinuation, ModelInputBlock, ModelReasoningEffort,
    ModelRequest,
};

fn transfer() -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "profile-1".to_owned(),
        provider_kind: "openai".to_owned(),
        model: "reviewed-model".to_owned(),
        destination: "openai".to_owned(),
        destination_trust: crate::AiDestinationTrust::ManagedProvider,
        capability: crate::AiEgressCapability::ToolResult,
        scope: crate::AiScope::new("project", "test"),
        session_id: None,
        run_id: None,
        sources: Vec::new(),
        estimated_bytes: 1,
        estimated_tokens: 1,
        attachment_count: 0,
        purpose: "continue_tool_result".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "egress-v1".to_owned(),
        consent_reference: None,
    }
}

fn empty_request(effort: ModelReasoningEffort) -> ModelRequest {
    ModelRequest {
        model: "reviewed-model".to_owned(),
        instructions: Vec::new(),
        input: Vec::new(),
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: effort,
        output_schema: None,
        maximum_output_tokens: Some(128),
    }
}

#[test]
fn native_approved_outcome_is_distinct_from_consumed_callback_and_binds_exact_wrapper() {
    let value = serde_json::json!({"formatVersion":1,"kind":"FrameworkApprovedToolOutcome","toolCallId":uuid::Uuid::new_v4(),"providerCallId":"consumed-call","toolId":"records.update","state":"completed","output":{"changed":true}});
    let mut manifest = transfer();
    manifest.sources.push(crate::AiDataSourceRef {
        kind: "native_approved_outcome".to_owned(),
        reference: crate::orm_native_approvals::native_receipt_hash(&value).unwrap(),
        classification: crate::DataClassification::Internal,
        trust: crate::AiSourceTrust::TrustedRuntime,
    });
    let continuation = AiAgentContinuation::from_native_approved_outcome(
        ModelContinuation::ProviderResponse {
            response_id: "settled-turn".to_owned(),
        },
        ModelReasoningEffort::Low,
        value,
        manifest,
    )
    .unwrap();
    let mut request = empty_request(ModelReasoningEffort::Low);
    continuation
        .clone()
        .apply_with_transfers(&mut request)
        .unwrap();
    assert!(matches!(
        request.input.as_slice(),
        [ModelInputBlock::Json { .. }]
    ));
    assert!(
        !request
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
    );
    let mut altered = continuation.checkpoint_value();
    altered["input"][0]["value"]["output"] = serde_json::json!({"changed":false});
    assert!(AiAgentContinuation::from_checkpoint_value(altered).is_err());
    let mut legacy = continuation.checkpoint_value();
    legacy["formatVersion"] = serde_json::json!(3);
    assert!(AiAgentContinuation::from_checkpoint_value(legacy).is_err());
    let mut invented = continuation.checkpoint_value();
    invented["input"][0]["value"]["extra"] = serde_json::json!(true);
    assert!(AiAgentContinuation::from_checkpoint_value(invented).is_err());
}

#[test]
fn continuation_checkpoint_and_application_fence_exact_effort() {
    let continuation = AiAgentContinuation::from_subscription_result(
        ModelContinuation::ProviderResponse {
            response_id: "response-1".to_owned(),
        },
        ModelReasoningEffort::XHigh,
        "call-1".to_owned(),
        "records.read".to_owned(),
        serde_json::json!({"record": 1}),
        transfer(),
        Vec::new(),
    )
    .expect("effort-bound continuation should validate");
    assert_eq!(
        continuation.checkpoint_value()["reasoningEffort"],
        serde_json::json!("xhigh")
    );

    let mut exact = empty_request(ModelReasoningEffort::XHigh);
    continuation
        .clone()
        .apply_with_transfers(&mut exact)
        .expect("exact effort should continue");
    assert_eq!(exact.reasoning_effort, ModelReasoningEffort::XHigh);
    assert_eq!(
        exact.reasoning_summary,
        crate::ModelReasoningSummaryRequest::Disabled
    );

    let mut swapped = empty_request(ModelReasoningEffort::High);
    assert!(matches!(
        continuation.clone().apply_with_transfers(&mut swapped),
        Err(AiError::Conflict)
    ));
    assert!(swapped.input.is_empty() && swapped.continuation.is_none());

    let mut unknown = continuation.checkpoint_value();
    unknown["reasoningEffort"] = serde_json::json!("minimal");
    assert!(matches!(
        AiAgentContinuation::from_checkpoint_value(unknown),
        Err(AiError::PersistenceFailed)
    ));

    let mut legacy = continuation.checkpoint_value();
    legacy["formatVersion"] = serde_json::json!(2);
    legacy
        .as_object_mut()
        .expect("checkpoint should be an object")
        .remove("reasoningEffort");
    let legacy = AiAgentContinuation::from_checkpoint_value(legacy)
        .expect("legacy checkpoints should preserve the old unspecified behavior");
    legacy
        .apply_with_transfers(&mut empty_request(ModelReasoningEffort::Unspecified))
        .expect("legacy continuation should remain unspecified");
}
