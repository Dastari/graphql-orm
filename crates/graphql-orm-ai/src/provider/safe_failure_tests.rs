use crate::AiError;

use super::*;

#[test]
fn tool_surface_share_is_bounded_by_and_separable_from_the_egress_ceiling() {
    let tool = |index: usize| ModelToolDefinition {
        tool_id: format!("records.read_{index}"),
        provider_name: format!("records_read_{index}"),
        fingerprint: "f".repeat(64),
        description: "Read one record page.".to_owned(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"first": {"type": "integer"}},
            "required": ["first"],
            "additionalProperties": false,
        }),
        strict: true,
        defer_loading: false,
    };
    let mut request = ModelRequest {
        model: "reviewed-model".to_owned(),
        instructions: vec!["Answer briefly.".to_owned()],
        input: Vec::new(),
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(128),
    };
    for provider_kind in [ProviderKind::OpenAi, ProviderKind::Anthropic] {
        request.tools.clear();
        assert_eq!(
            request
                .conservative_provider_tool_surface_tokens(&provider_kind)
                .unwrap(),
            0
        );
        let without_tools = request
            .conservative_provider_egress_tokens(&provider_kind)
            .unwrap();
        request.tools = (0..16).map(tool).collect();
        let total = request
            .conservative_provider_egress_tokens(&provider_kind)
            .unwrap();
        let surface = request
            .conservative_provider_tool_surface_tokens(&provider_kind)
            .unwrap();
        assert!(surface > 0 && surface <= total);
        // The remainder is exactly the per-turn content and fixed overhead.
        assert_eq!(total - surface, without_tools);
    }
}

#[test]
fn reasoning_effort_is_closed_and_unknown_values_fail_closed() {
    let values = [
        (ModelReasoningEffort::Unspecified, "unspecified"),
        (ModelReasoningEffort::None, "none"),
        (ModelReasoningEffort::Low, "low"),
        (ModelReasoningEffort::Medium, "medium"),
        (ModelReasoningEffort::High, "high"),
        (ModelReasoningEffort::XHigh, "xhigh"),
        (ModelReasoningEffort::Max, "max"),
        (ModelReasoningEffort::Ultra, "ultra"),
    ];
    for (effort, encoded) in values {
        assert_eq!(effort.as_str(), encoded);
        assert_eq!(
            serde_json::to_string(&effort).expect("effort should serialize"),
            format!("\"{encoded}\"")
        );
        assert_eq!(
            serde_json::from_str::<ModelReasoningEffort>(&format!("\"{encoded}\""))
                .expect("closed effort should deserialize"),
            effort
        );
    }
    assert!(serde_json::from_str::<ModelReasoningEffort>("\"minimal\"").is_err());
    assert!(serde_json::from_str::<ModelReasoningEffort>("\"MAX\"").is_err());
    assert_eq!(ModelReasoningEffort::Unspecified.wire_value(), None);
    assert_eq!(ModelReasoningEffort::None.wire_value(), Some("none"));
}

#[test]
fn reasoning_effort_profiles_are_exact_model_specific_and_validated() {
    let profile = ModelReasoningEffortProfile::new(
        "reviewed-model",
        [ModelReasoningEffort::Low, ModelReasoningEffort::High],
        ModelReasoningEffort::Low,
    )
    .expect("reviewed subset should validate");
    let capabilities = ProviderCapabilities {
        reasoning_effort_profiles: vec![profile.clone()],
        ..ProviderCapabilities::default()
    };
    assert_eq!(profile.default(), ModelReasoningEffort::Low);
    assert_eq!(
        profile.supported().iter().copied().collect::<Vec<_>>(),
        vec![ModelReasoningEffort::Low, ModelReasoningEffort::High]
    );
    for effort in [
        ModelReasoningEffort::Unspecified,
        ModelReasoningEffort::Low,
        ModelReasoningEffort::High,
    ] {
        capabilities
            .validate_reasoning_effort("reviewed-model", effort)
            .expect("admitted exact-model effort should validate");
    }
    for (model, effort) in [
        ("reviewed-model", ModelReasoningEffort::None),
        ("other-model", ModelReasoningEffort::Low),
    ] {
        assert!(matches!(
            capabilities.validate_reasoning_effort(model, effort),
            Err(ProviderError::Unsupported)
        ));
    }
    assert!(
        ModelReasoningEffortProfile::new(
            "reviewed-model",
            [ModelReasoningEffort::Low],
            ModelReasoningEffort::High,
        )
        .is_err()
    );
    assert!(
        ModelReasoningEffortProfile::new(
            "reviewed-model",
            [ModelReasoningEffort::Unspecified],
            ModelReasoningEffort::Unspecified,
        )
        .is_err()
    );

    let malformed: ModelReasoningEffortProfile = serde_json::from_value(serde_json::json!({
        "model": "reviewed-model",
        "supported": ["low"],
        "default": "high"
    }))
    .expect("serde shape is intentionally validated at capability admission");
    let malformed_capabilities = ProviderCapabilities {
        reasoning_effort_profiles: vec![malformed],
        ..ProviderCapabilities::default()
    };
    assert!(matches!(
        malformed_capabilities
            .validate_reasoning_effort("reviewed-model", ModelReasoningEffort::Low),
        Err(ProviderError::InvalidConfiguration(_))
    ));
    let duplicate_capabilities = ProviderCapabilities {
        reasoning_effort_profiles: vec![profile.clone(), profile],
        ..ProviderCapabilities::default()
    };
    assert!(matches!(
        duplicate_capabilities
            .validate_reasoning_effort("reviewed-model", ModelReasoningEffort::Low),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn provider_failure_categories_are_closed_and_content_free() {
    let categories = [
        AiProviderFailureCategory::ProcessExit,
        AiProviderFailureCategory::Timeout,
        AiProviderFailureCategory::TransportUnavailable,
        AiProviderFailureCategory::RateLimit,
        AiProviderFailureCategory::ProviderRejection,
        AiProviderFailureCategory::ProtocolViolation,
        AiProviderFailureCategory::ProtocolFrameLimit,
        AiProviderFailureCategory::ProtocolSessionMismatch,
        AiProviderFailureCategory::ProtocolModelMismatch,
        AiProviderFailureCategory::ProtocolResponse,
        AiProviderFailureCategory::ProtocolInternalReload,
        AiProviderFailureCategory::ProtocolSdk,
        AiProviderFailureCategory::ProtocolToolLifecycle,
        AiProviderFailureCategory::ProtocolNativeTool,
        AiProviderFailureCategory::ProtocolSideInference,
        AiProviderFailureCategory::ProtocolBackgroundActivity,
        AiProviderFailureCategory::ProtocolUnknownNotification,
        AiProviderFailureCategory::InvalidDynamicToolCall,
        AiProviderFailureCategory::RetainedResumeRejection,
        AiProviderFailureCategory::Cancellation,
        AiProviderFailureCategory::PersistenceFenceLoss,
    ];
    for category in categories {
        let code = category.as_str();
        assert!(!code.is_empty() && code.len() <= 64);
        assert!(
            code.bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        );
        assert_eq!(
            ProviderError::Classified(category).safe_category(),
            category
        );
    }
    let sensitive = "secret-provider-body bearer-token cursor-value";
    let error = ProviderError::Classified(AiProviderFailureCategory::ProtocolViolation);
    assert!(!format!("{error:?} {error}").contains(sensitive));
    let bound = ProviderError::NewlyBoundTurnRejected(
        AiProviderBoundTurnRejection::FrozenDefinitionMismatch,
    );
    assert_eq!(
        bound.safe_category(),
        AiProviderFailureCategory::ProviderRejection
    );
    let bound_text = format!("{bound:?} {bound}");
    assert!(bound_text.contains("provider_bound_turn_frozen_definition_mismatch"));
    assert!(!bound_text.contains(sensitive));
    let retained =
        ProviderError::RetainedTurnRejected(AiProviderRetainedTurnRejection::ResumeLifecycle);
    assert_eq!(
        retained.safe_category(),
        AiProviderFailureCategory::RetainedResumeRejection
    );
    let retained_text = format!("{retained:?} {retained}");
    assert!(retained_text.contains("provider_retained_turn_resume_lifecycle"));
    assert!(!retained_text.contains(sensitive));

    struct DefaultBoundTurnSink(std::sync::Mutex<Vec<AiProviderFailureCategory>>);
    impl AiProviderFailureDiagnosticSink for DefaultBoundTurnSink {
        fn record(&self, category: AiProviderFailureCategory) {
            self.0
                .lock()
                .expect("bound-turn diagnostic lock should remain available")
                .push(category);
        }
    }
    let sink = DefaultBoundTurnSink(std::sync::Mutex::new(Vec::new()));
    sink.record_newly_bound_turn_rejection(
        AiProviderBoundTurnRejection::BootstrapFingerprintMismatch,
    );
    sink.record_retained_turn_rejection(AiProviderRetainedTurnRejection::TurnPreparation);
    assert_eq!(
        sink.0
            .lock()
            .expect("bound-turn diagnostic lock should remain available")
            .as_slice(),
        &[
            AiProviderFailureCategory::ProviderRejection,
            AiProviderFailureCategory::RetainedResumeRejection,
        ]
    );

    let denied = classify_safe_application_tool_error(&AiError::Forbidden)
        .expect("authorization denial is a safe tool failure");
    let envelope = AiApplicationToolFailureEnvelope::new(denied);
    let encoded = envelope.to_json();
    assert_eq!(encoded["ok"], false);
    assert_eq!(encoded["code"], "authorization_denied");
    assert_eq!(encoded["retryable"], false);
    assert!(!format!("{encoded}").contains("policy"));
    assert_eq!(
        classify_safe_application_tool_error(&AiError::ResultBudgetExceeded),
        Some(AiApplicationToolFailureCode::ResultBudgetExceeded)
    );
    assert!(classify_safe_application_tool_error(&AiError::Conflict).is_none());
    assert!(classify_safe_application_tool_error(&AiError::PersistenceFailed).is_none());
}
