//! Public API coverage for provider activity ordering and lifecycle validation.

use std::time::Instant;

use graphql_orm_ai::{
    AiLiveDeltaCoalescerLimits, AiProviderActivityCoalescer, AiProviderActivityPayload,
    ProviderCitation, ProviderEvent,
};

fn citation() -> ProviderCitation {
    ProviderCitation::new(
        "https://example.test/source".to_owned(),
        Some("Example".to_owned()),
        "output-1".to_owned(),
        0,
        0,
        2,
        8,
    )
    .expect("test citation should validate")
}

#[test]
fn citation_rejects_wildcard_authorities() {
    assert!(
        ProviderCitation::new(
            "https://*.example.test/source".to_owned(),
            None,
            "output-1".to_owned(),
            0,
            0,
            0,
            1,
        )
        .is_err()
    );
}

#[test]
fn structured_activity_flushes_visible_content_in_provider_order() {
    let now = Instant::now();
    let mut coalescer = AiProviderActivityCoalescer::new(AiLiveDeltaCoalescerLimits::default());
    assert!(
        coalescer
            .push_event(
                &ProviderEvent::ReasoningSummaryDelta {
                    text: "checking".to_owned(),
                },
                now,
            )
            .expect("summary should buffer")
            .is_empty()
    );
    let activities = coalescer
        .push_event(
            &ProviderEvent::BuiltinToolStarted {
                call_id: "search-1".to_owned(),
                kind: "web_search".to_owned(),
            },
            now,
        )
        .expect("hosted start should validate");
    assert_eq!(activities.len(), 2);
    assert!(matches!(
        activities[0].payload(),
        AiProviderActivityPayload::ReasoningSummary { text } if text == "checking"
    ));
    assert!(matches!(
        activities[1].payload(),
        AiProviderActivityPayload::HostedToolStarted { call_id, kind }
            if call_id == "search-1" && kind == "web_search"
    ));
    assert_eq!(activities[0].sequence(), 0);
    assert_eq!(activities[1].sequence(), 1);
}

#[test]
fn citation_and_completion_retain_order_without_result_body() {
    let now = Instant::now();
    let mut coalescer = AiProviderActivityCoalescer::new(AiLiveDeltaCoalescerLimits::default());
    let started = coalescer
        .push_event(
            &ProviderEvent::BuiltinToolStarted {
                call_id: "search-1".to_owned(),
                kind: "web_search".to_owned(),
            },
            now,
        )
        .expect("start should validate");
    let cited = coalescer
        .push_event(
            &ProviderEvent::Citation {
                citation: citation(),
            },
            now,
        )
        .expect("citation should validate");
    let completed = coalescer
        .push_event(
            &ProviderEvent::BuiltinToolCompleted {
                call_id: "search-1".to_owned(),
                result: serde_json::json!({"secret": "must-not-enter-activity"}),
            },
            now,
        )
        .expect("completion should validate");

    assert_eq!(started[0].sequence(), 0);
    assert_eq!(cited[0].sequence(), 1);
    assert_eq!(completed[0].sequence(), 2);
    assert!(matches!(
        completed[0].payload(),
        AiProviderActivityPayload::HostedToolCompleted { kind, .. }
            if kind == "web_search"
    ));
}

#[test]
fn duplicate_or_unpaired_hosted_lifecycle_fails_closed() {
    let now = Instant::now();
    let mut coalescer = AiProviderActivityCoalescer::new(AiLiveDeltaCoalescerLimits::default());
    assert!(
        coalescer
            .push_event(
                &ProviderEvent::BuiltinToolCompleted {
                    call_id: "missing".to_owned(),
                    result: serde_json::Value::Null,
                },
                now,
            )
            .is_err()
    );
    coalescer
        .push_event(
            &ProviderEvent::BuiltinToolStarted {
                call_id: "search-1".to_owned(),
                kind: "web_search".to_owned(),
            },
            now,
        )
        .expect("start should validate");
    assert!(
        coalescer
            .push_event(
                &ProviderEvent::BuiltinToolStarted {
                    call_id: "search-1".to_owned(),
                    kind: "web_search".to_owned(),
                },
                now,
            )
            .is_err()
    );
}
