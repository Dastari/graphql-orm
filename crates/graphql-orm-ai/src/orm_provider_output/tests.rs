//! Unit tests for provider-output normalization and background output preparation.

mod normalized_block_tests {
    use time::Duration;

    use crate::{ProviderCitation, ProviderEvent};

    use super::super::AiProviderOutputLimits;
    use super::super::blocks::normalize_blocks;

    #[test]
    fn final_blocks_preserve_provider_activity_order_and_citation_provenance() {
        let citation = ProviderCitation::new(
            "https://example.test/source".to_owned(),
            Some("Example".to_owned()),
            "output-1".to_owned(),
            0,
            0,
            1,
            8,
        )
        .expect("test citation should validate");
        let blocks = normalize_blocks(
            &[
                ProviderEvent::ReasoningSummaryDelta {
                    text: "checked".to_owned(),
                },
                ProviderEvent::Citation { citation },
                ProviderEvent::TextDelta {
                    text: "answer".to_owned(),
                },
            ],
            AiProviderOutputLimits::new(4_096, 16, 256, 32_768, Duration::minutes(5))
                .expect("test limits should validate"),
        )
        .expect("ordered provider blocks should normalize");

        assert_eq!(
            blocks
                .iter()
                .map(|block| block.kind.as_str())
                .collect::<Vec<_>>(),
            vec!["reasoning_summary", "citation", "text"]
        );
        assert_eq!(
            blocks[1]
                .value
                .get("outputItemId")
                .and_then(serde_json::Value::as_str),
            Some("output-1")
        );
    }
}

#[cfg(all(test, feature = "provider-openai-core"))]
mod background_output_tests {
    use time::Duration;
    use uuid::Uuid;

    use crate::{
        AiContentProtectionMode, AiContentProtectionPolicy, AiRunId, AiScope, ProviderEvent,
    };

    use super::super::{
        AiProviderOutputLimits, BackgroundProviderOutputPreparation,
        prepare_background_provider_output,
    };

    #[tokio::test]
    async fn background_output_uses_canonical_string_preview() {
        let scope = AiScope::new("tenant", "tenant-1").with_tenant_id("tenant-1");
        let prepared = prepare_background_provider_output(
            &crate::DatabaseManagedContentProtector,
            &AiContentProtectionPolicy {
                scope: scope.clone(),
                mode: AiContentProtectionMode::DatabaseManaged,
                key_policy_reference: None,
                version: 1,
                ready: true,
            },
            BackgroundProviderOutputPreparation {
                message_id: Uuid::new_v4(),
                event_id: Uuid::new_v4(),
                inbox_event_id: Uuid::new_v4(),
                run_id: AiRunId::new(),
                attempt_id: Uuid::new_v4(),
                lease_generation: 1,
                provider_model: "test-model".to_owned(),
                provider_response_id: "response-1".to_owned(),
                budget_reservation_id: Uuid::new_v4(),
                correlation_id: "correlation-1".to_owned(),
                owner_principal_kind: "user".to_owned(),
                owner_subject: "user-1".to_owned(),
                scope,
            },
            &[ProviderEvent::TextDelta {
                text: "background response".to_owned(),
            }],
            AiProviderOutputLimits::new(64, 8, 16, 256, Duration::minutes(5))
                .expect("background output limits should validate"),
        )
        .await
        .expect("background provider output should prepare");

        assert_eq!(
            prepared
                .protected_preview
                .get("value")
                .and_then(serde_json::Value::as_str),
            Some("background respo")
        );
    }
}
