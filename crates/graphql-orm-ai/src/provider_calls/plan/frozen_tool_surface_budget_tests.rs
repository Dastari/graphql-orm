//! Context-budget admission against a frozen tool surface.

use super::construction::task_context_budget_admission;
use crate::{AiError, ModelContinuationMode, ModelRequest, ProviderKind};

// A retained Codex-style request: a large generated catalogue frozen at registration and a
// small task-context continuation, sized with the real conservative projection helpers.
fn request(tool_count: usize, task_context_bytes: usize) -> ModelRequest {
    let tool = |index: usize| crate::ModelToolDefinition {
        tool_id: format!("records.read_{index}"),
        provider_name: format!("records_read_{index}"),
        fingerprint: "f".repeat(64),
        description: "Read one generated record page with bounded filters.".repeat(8),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"first": {"type": "integer"}, "after": {"type": "string"}},
            "required": ["first"],
            "additionalProperties": false,
        }),
        strict: false,
        defer_loading: false,
    };
    ModelRequest {
        model: "reviewed-model".to_owned(),
        instructions: vec!["Continue the approved task.".to_owned()],
        input: vec![crate::ModelInputBlock::Text {
            text: "c".repeat(task_context_bytes),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: (0..tool_count).map(tool).collect(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(1_024),
    }
}

fn figures(request: &ModelRequest) -> (u64, u64) {
    let kind = ProviderKind::LocalHarness;
    (
        request.conservative_provider_egress_tokens(&kind).unwrap(),
        request
            .conservative_provider_tool_surface_tokens(&kind)
            .unwrap(),
    )
}

#[test]
fn frozen_surface_larger_than_the_reservation_admits_a_small_task_context() {
    let reservation = 100_000;
    let (whole, surface) = figures(&request(250, 4_000));
    assert!(
        surface > reservation && whole > reservation,
        "{whole} {surface}"
    );
    assert!(whole - surface < reservation);
    assert!(matches!(
        task_context_budget_admission(reservation, whole, surface, true),
        Ok(true)
    ));
    // A reservation covering the whole figure keeps the ordinary admission.
    assert!(matches!(
        task_context_budget_admission(whole, whole, surface, true),
        Ok(false)
    ));
}

#[test]
fn task_context_alone_above_the_reservation_is_still_denied() {
    let reservation = 100_000;
    let (whole, surface) = figures(&request(250, 120_000));
    assert!(whole - surface > reservation);
    assert!(matches!(
        task_context_budget_admission(reservation, whole, surface, true),
        Err(AiError::PreTransportBudgetDenied)
    ));
    // Without a provider-retained continuation the surface travels with the turn.
    let (whole, surface) = figures(&request(250, 4_000));
    assert!(matches!(
        task_context_budget_admission(reservation, whole, surface, false),
        Err(AiError::PreTransportBudgetDenied)
    ));
}
