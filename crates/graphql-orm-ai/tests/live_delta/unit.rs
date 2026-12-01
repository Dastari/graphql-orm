use super::*;
use crate::ProviderEvent;

fn limits(maximum_bytes: usize) -> AiLiveDeltaCoalescerLimits {
    AiLiveDeltaCoalescerLimits::new(std::time::Duration::from_millis(50), maximum_bytes)
        .expect("test limits should validate")
}

#[test]
fn rejects_bounds_weaker_than_the_runtime_contract() {
    assert!(AiLiveDeltaCoalescerLimits::new(std::time::Duration::from_millis(51), 4_096).is_err());
    assert!(AiLiveDeltaCoalescerLimits::new(std::time::Duration::from_millis(50), 4_097).is_err());
    assert!(AiLiveDeltaCoalescerLimits::new(std::time::Duration::ZERO, 4_096).is_err());
}

#[test]
fn byte_ceiling_splits_only_on_utf8_boundaries() {
    let start = Instant::now();
    let mut coalescer = AiLiveDeltaCoalescer::new(limits(7));
    let batches = coalescer
        .push_event(
            &ProviderEvent::TextDelta {
                text: "ab😀cd😀ef".to_owned(),
            },
            start,
        )
        .expect("valid text should coalesce");
    let mut batches = batches;
    batches.extend(coalescer.flush_all().expect("remainder should flush"));

    assert_eq!(
        batches
            .iter()
            .map(AiLiveDeltaBatch::text)
            .collect::<Vec<_>>(),
        vec!["ab😀c", "d😀ef"]
    );
    assert!(batches.iter().all(|batch| batch.text().len() <= 7));
    assert_eq!(batches[0].sequence(), 0);
    assert_eq!(batches[1].sequence(), 1);
}

#[test]
fn timer_flushes_idle_text_at_fifty_milliseconds() {
    let start = Instant::now();
    let mut coalescer = AiLiveDeltaCoalescer::new(limits(4_096));
    assert!(
        coalescer
            .push_event(
                &ProviderEvent::TextDelta {
                    text: "partial".to_owned(),
                },
                start,
            )
            .expect("text should buffer")
            .is_empty()
    );
    assert!(
        coalescer
            .flush_due(start + std::time::Duration::from_millis(49))
            .expect("early flush should be valid")
            .is_empty()
    );
    let batches = coalescer
        .flush_due(start + std::time::Duration::from_millis(50))
        .expect("due flush should succeed");
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].text(), "partial");
}

#[test]
fn interleaved_visible_kinds_flush_in_first_fragment_order() {
    let start = Instant::now();
    let mut coalescer = AiLiveDeltaCoalescer::new(limits(4_096));
    let mut batches = coalescer
        .push_event(
            &ProviderEvent::ReasoningSummaryDelta {
                text: "summary".to_owned(),
            },
            start,
        )
        .expect("summary should buffer");
    batches.extend(
        coalescer
            .push_event(
                &ProviderEvent::TextDelta {
                    text: "answer".to_owned(),
                },
                start,
            )
            .expect("text should buffer"),
    );
    batches.extend(coalescer.flush_all().expect("all batches should flush"));

    assert_eq!(batches[0].kind(), AiLiveDeltaKind::ReasoningSummary);
    assert_eq!(batches[1].kind(), AiLiveDeltaKind::Text);
}

#[test]
fn structured_events_never_enter_visible_delta_batches() {
    let mut coalescer = AiLiveDeltaCoalescer::new(limits(4_096));
    let batches = coalescer
        .push_event(
            &ProviderEvent::ToolCallCompleted {
                call_id: "call-1".to_owned(),
                arguments: serde_json::json!({"secret": "not-a-live-delta"}),
            },
            Instant::now(),
        )
        .expect("structured event should be ignored");
    assert!(batches.is_empty());
    assert!(
        coalescer
            .flush_all()
            .expect("empty flush should succeed")
            .is_empty()
    );
}
