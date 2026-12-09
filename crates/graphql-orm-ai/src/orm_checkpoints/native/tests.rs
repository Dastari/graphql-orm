//! Unit tests for native approval checkpoint callback ordering.

use serde_json::json;
use uuid::Uuid;

use super::support::validate_native_order;
use super::types::NativeOutcomeKind;
use crate::AiNativeToolControlKind;
use crate::orm_checkpoints::payloads::ProviderToolSnapshot;

#[test]
fn native_order_requires_complete_unique_ordered_callbacks_and_exact_pending_identity() {
    let requests = (0..4)
        .map(|index| ProviderToolSnapshot {
            call_id: format!("call-{index}"),
            tool_id: "registered-tool".to_owned(),
            provider_name: None,
            tool_fingerprint: "a".repeat(64),
            arguments: json!({}),
        })
        .collect::<Vec<_>>();
    let ids = (0..4).map(|_| Uuid::new_v4()).collect::<Vec<_>>();
    let candidate = ids[1];
    let good = vec![
        (0, ids[0], "call-0", NativeOutcomeKind::Application, None),
        (
            1,
            ids[1],
            "call-1",
            NativeOutcomeKind::FrameworkControl,
            Some(AiNativeToolControlKind::ApprovalPending),
        ),
        (
            2,
            ids[2],
            "call-2",
            NativeOutcomeKind::FrameworkControl,
            Some(AiNativeToolControlKind::ConsequentialCallsPaused),
        ),
        (3, ids[3], "call-3", NativeOutcomeKind::Application, None),
    ];
    assert!(validate_native_order(1, candidate, &requests, good.clone()).is_ok());
    assert!(validate_native_order(1, candidate, &requests, good[..3].iter().copied()).is_err());
    let mut bad = good.clone();
    bad.push(good[3]);
    assert!(validate_native_order(1, candidate, &requests, bad).is_err());
    let mut bad = good.clone();
    bad.swap(0, 3);
    assert!(validate_native_order(1, candidate, &requests, bad).is_err());
    let mut bad = good.clone();
    bad[2].1 = candidate;
    assert!(validate_native_order(1, candidate, &requests, bad).is_err());
    let mut bad = good.clone();
    bad[2].2 = "call-1";
    assert!(validate_native_order(1, candidate, &requests, bad).is_err());
    let mut bad = good.clone();
    bad[0].4 = Some(AiNativeToolControlKind::ApprovalPending);
    assert!(validate_native_order(1, candidate, &requests, bad).is_err());
    let mut bad = good.clone();
    bad[2].4 = Some(AiNativeToolControlKind::ApprovalPending);
    assert!(validate_native_order(1, candidate, &requests, bad).is_err());
    let mut bad = good.clone();
    bad[0].3 = NativeOutcomeKind::FrameworkControl;
    bad[0].4 = Some(AiNativeToolControlKind::ConsequentialCallsPaused);
    assert!(validate_native_order(1, candidate, &requests, bad).is_err());
    assert!(validate_native_order(1, Uuid::new_v4(), &requests, good.clone()).is_err());
    assert!(validate_native_order(0, candidate, &requests, good.clone()).is_err());
    assert!(validate_native_order(4, candidate, &requests, good).is_err());
}
