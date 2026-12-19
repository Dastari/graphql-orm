//! Quota observations through an in-memory, one-turn wire process.

use std::sync::Arc;

use futures::TryStreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::AiClaudeCodeWireProcess;
use super::tests_support::{
    GOLDEN_MODEL, GOLDEN_SESSION_ID, ScriptedTransport, golden_assistant_text,
    golden_init_response, golden_rate_limit_event, golden_registration, golden_result_success,
    golden_system_init, golden_user_replay_for_plain, unbound_registration,
};
use crate::providers::claude_code_provider::AiClaudeCodeRunProcess;
use crate::{
    AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessQuotaUpdate, AiProviderFailureCategory,
    AiQuotaPatch, AiQuotaWindowKind, ProviderError, ProviderEvent, apply_quota_update,
};

fn instance(name: &str) -> AiHarnessInstanceId {
    AiHarnessInstanceId::new(name).unwrap()
}

fn session_tick() -> Value {
    let mut event = golden_rate_limit_event();
    // Keep the pre-replay and mismatch fixtures eligible for observation past 2027.
    event["rate_limit_info"]["resetsAt"] = json!(4_102_444_800_i64);
    event
}

async fn turn(
    name: &str,
    ticks: Vec<Value>,
    observer: Option<mpsc::Sender<AiHarnessQuotaUpdate>>,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let registration = Arc::new(
        golden_registration("claude-quota", vec![], false)
            .with_provider_instance_id(instance(name)),
    );
    let mut frames = vec![
        session_tick(), // Before initialize completes.
        golden_init_response("init-1"),
        session_tick(), // Before system/init.
        golden_system_init(&registration),
        session_tick(), // Before replay.
        golden_user_replay_for_plain("hi"),
    ];
    frames.extend(ticks);
    frames.extend([
        golden_assistant_text("msg_1", GOLDEN_MODEL, "hello", 50, 100, 25, 10),
        golden_result_success(GOLDEN_MODEL, 50, 100, 25, 10, 1),
    ]);
    let mut process =
        AiClaudeCodeWireProcess::new(registration, Arc::new(ScriptedTransport::new(frames)))?;
    if let Some(observer) = observer {
        process = process.with_quota_observer(&instance(name), observer)?;
    }
    process.initialize().await?;
    process
        .prompt(vec!["hi".to_owned()], None)
        .await?
        .try_collect()
        .await
}

#[tokio::test]
async fn observes_only_attested_windows_and_merges_sparse_ticks_without_provider_metadata() {
    let (tx, mut rx) = mpsc::channel(8);
    let mut first = session_tick();
    first["uuid"] = json!("private-sentinel");
    first["rate_limit_info"]["displayHint"] = json!("private-sentinel");
    let second = json!({
        "type": "rate_limit_event", "session_id": GOLDEN_SESSION_ID,
        "rate_limit_info": {"status":"allowed_warning", "rateLimitType":"seven_day", "utilization":0.75}
    });
    let events = turn("isolated-a", vec![first, second], Some(tx))
        .await
        .unwrap();
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));
    let first = rx.try_recv().unwrap();
    let second = rx.try_recv().unwrap();
    assert!(rx.try_recv().is_err());
    let output = format!("{events:?}{first:?}{second:?}");
    assert!(!output.contains("private-sentinel"));
    assert!(!output.contains(GOLDEN_SESSION_ID));
    assert_eq!(first.instance_id, instance("isolated-a"));
    assert_eq!(first.driver_kind, AiHarnessDriverKind::claude_code());
    assert!(first.checked_at > 0);
    assert_eq!(first.credential_fingerprint, None);
    assert_eq!(first.needs_usage_access, None);
    assert_eq!(first.zero_spend_cap, None);
    assert_eq!(first.unavailable, AiQuotaPatch::Unchanged);
    assert_eq!(first.reset_credits, AiQuotaPatch::Unchanged);
    assert!(first.remove_window_ids.is_empty());
    let snapshot = apply_quota_update(None, first).unwrap();
    let merged = apply_quota_update(Some(&snapshot), second).unwrap();
    let [session, week] = merged.windows.as_slice() else {
        panic!("expected two windows")
    };
    assert_eq!(session.id, "five_hour");
    assert_eq!(session.kind, AiQuotaWindowKind::Session);
    assert_eq!(session.used_percent, 15.0);
    assert_eq!(session.resets_at, Some(4_102_444_800));
    assert_eq!(week.id, "seven_day");
    assert_eq!(week.kind, AiQuotaWindowKind::Weekly);
    assert_eq!(week.used_percent, 75.0);
    assert_eq!(week.resets_at, None);
}

fn tick(info: Value) -> Value {
    json!({"type": "rate_limit_event", "rate_limit_info": info})
}

#[tokio::test]
async fn sparse_unsupported_expired_and_invalid_values_do_not_invent_quota() {
    let (tx, mut rx) = mpsc::channel(32);
    let mut ticks = vec![
        json!({"type":"rate_limit_event"}),
        tick(json!({"status":"rejected","rateLimitType":"five_hour"})),
        tick(json!({"status":"allowed","utilization":0.2})),
        tick(json!({"rateLimitType":"five_hour","utilization":0.3})),
    ];
    for (key, value) in [
        ("status", json!("other")),
        ("rateLimitType", json!("seven_day_sonnet")),
        ("rateLimitType", json!("overage")),
        ("rateLimitType", json!("private-sentinel")),
        ("utilization", json!(null)),
        ("utilization", json!("0.1")),
        ("utilization", json!(-0.1)),
        ("utilization", json!(1.1)),
        ("resetsAt", json!(-1)),
        ("resetsAt", json!(1)),
        ("resetsAt", json!(4.5)),
        ("resetsAt", json!("4102444800")),
        ("resetsAt", json!(crate::MAX_AI_USAGE_TIMESTAMP_SECONDS + 1)),
        ("resetsAt", json!(4_102_444_800_000_i64)),
    ] {
        let mut info = json!({"status":"allowed","rateLimitType":"five_hour","utilization":0.5});
        info[key] = value;
        ticks.push(tick(info));
    }
    turn("isolated-a", ticks, Some(tx)).await.unwrap();
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn mismatches_and_sensitive_fields_still_fail_before_observation() {
    for (key, value) in [
        ("session_id", json!("private-sentinel")),
        ("instance_id", json!("isolated-b")),
        ("account", json!("private-sentinel")),
        ("rate_limit_info", json!([])),
        ("rate_limit_info", json!({"newTokens":42})),
    ] {
        let (tx, mut rx) = mpsc::channel(1);
        let mut event = session_tick();
        event[key] = value;
        let error = turn("isolated-a", vec![event], Some(tx)).await.unwrap_err();
        if key == "session_id" {
            assert!(matches!(
                error,
                ProviderError::Classified(AiProviderFailureCategory::ProtocolSessionMismatch)
            ));
        }
        assert!(!format!("{error:?}").contains("private-sentinel"));
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn observer_requires_the_exact_frozen_instance() {
    for registration in [
        unbound_registration("claude-quota", vec![], false),
        golden_registration("claude-quota", vec![], false),
    ] {
        let process = AiClaudeCodeWireProcess::new(
            Arc::new(registration),
            Arc::new(ScriptedTransport::new(vec![])),
        )
        .unwrap();
        let (tx, _rx) = mpsc::channel(1);
        assert!(matches!(
            process.with_quota_observer(&instance("isolated-b"), tx),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }
}

#[tokio::test]
async fn concurrent_instances_do_not_share_updates() {
    let (tx_a, mut a) = mpsc::channel(1);
    let (tx_b, mut b) = mpsc::channel(1);
    let empty = tick(json!({"status":"allowed","rateLimitType":"five_hour","utilization":0}));
    let full = tick(json!({"status":"rejected","rateLimitType":"seven_day","utilization":1}));
    let (left, right) = tokio::join!(
        turn("isolated-a", vec![empty], Some(tx_a)),
        turn("isolated-b", vec![full], Some(tx_b)),
    );
    left.unwrap();
    right.unwrap();
    let a = a.try_recv().unwrap();
    let b = b.try_recv().unwrap();
    assert_eq!(a.instance_id, instance("isolated-a"));
    assert_eq!(b.instance_id, instance("isolated-b"));
    assert_eq!(a.windows[0].used_percent, 0.0);
    assert_eq!(b.windows[0].used_percent, 100.0);
    let snapshot = apply_quota_update(None, a).unwrap();
    assert!(apply_quota_update(Some(&snapshot), b).is_err());
}

#[tokio::test]
async fn no_observer_closed_or_full_queue_never_changes_usage_or_completion() {
    let (closed, receiver) = mpsc::channel(1);
    drop(receiver);
    let (full, mut receiver) = mpsc::channel(1);
    for observer in [None, Some(closed), Some(full)] {
        let event = tick(json!({"status":"allowed","rateLimitType":"five_hour","utilization":0.3}));
        let events = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            turn("isolated-a", vec![event.clone(), event], observer),
        )
        .await
        .expect("quota delivery must not block the turn")
        .unwrap();
        assert!(matches!(
            events.as_slice(),
            [
                ProviderEvent::ResponseStarted { .. },
                ProviderEvent::TextDelta { .. },
                ProviderEvent::Usage {
                    input_tokens: 175,
                    output_tokens: 10,
                    cached_input_tokens: 100
                },
                ProviderEvent::ResponseCompleted { .. }
            ]
        ));
    }
    assert_eq!(receiver.try_recv().unwrap().windows[0].used_percent, 30.0);
    assert!(receiver.try_recv().is_err());
}
