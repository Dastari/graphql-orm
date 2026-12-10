use super::*;

#[test]
fn tool_offer_caches_exact_projected_schema_and_refuses_invalid_replacements() {
    use serde_json::json;

    let mut definition = ModelToolDefinition {
        tool_id: "records.read".to_owned(),
        provider_name: "records_read".to_owned(),
        fingerprint: "registered-fingerprint".to_owned(),
        description: "Read a record".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {"limit": {"type": "integer"}},
            "required": [],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    };
    let canonical = ModelToolOffer::new(definition.clone());
    let projection = crate::OpenAiStrictToolProjection::compile(&definition.parameters)
        .expect("strict offer should project");
    definition.parameters = projection.provider_schema().clone();
    let projected = ModelToolOffer::new(definition.clone());
    let original_validator = projected.validator().unwrap();
    for call_id in ["call-1", "call-2"] {
        assert!(
            ProviderDynamicToolCall::from_offer(
                "turn-1",
                call_id,
                &projected,
                json!({"limit": null})
            )
            .is_ok()
        );
        assert!(
            ProviderInvalidDynamicToolCall::from_offer("turn-1", call_id, &projected, json!({}))
                .is_ok()
        );
        assert!(matches!(
            ProviderDynamicToolCall::from_offer("turn-1", call_id, &projected, json!({})),
            Err(ProviderError::Rejected)
        ));
        assert!(matches!(
            ProviderInvalidDynamicToolCall::from_offer(
                "turn-1",
                call_id,
                &projected,
                json!({"limit": null})
            ),
            Err(ProviderError::Rejected)
        ));
        assert!(std::ptr::eq(
            original_validator,
            projected.validator().unwrap()
        ));
    }
    assert!(canonical.validator().unwrap().is_valid(&json!({})));
    assert!(
        !canonical
            .validator()
            .unwrap()
            .is_valid(&json!({"limit": null}))
    );

    // A replacement can reuse the public ID, provider name and descriptor
    // fingerprint. Its invalid schema must never acquire the old validator.
    definition.parameters["properties"] = json!("invalid");
    let replacement = ModelToolOffer::new(definition);
    for _ in 0..2 {
        assert!(matches!(
            ProviderDynamicToolCall::from_offer(
                "turn-2",
                "call-1",
                &replacement,
                json!({"limit": null})
            ),
            Err(ProviderError::InvalidRequest)
        ));
        assert!(matches!(
            ProviderInvalidDynamicToolCall::from_offer("turn-2", "call-2", &replacement, json!({})),
            Err(ProviderError::InvalidRequest)
        ));
    }
    assert!(matches!(replacement.validator.get(), Some(None)));
}
