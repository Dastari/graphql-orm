//! `FencedTransport` write-fence poisoning and resolved entity-reference
//! deadline tests (mirroring `grok_acp_wire/tests_resolved_writes.rs`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::{Mutex, Notify};

use super::tests_support::{golden_init_response, golden_registration, ndjson};
use crate::providers::claude_code_provider::{AiClaudeCodePromptInput, AiClaudeCodeRunProcess};
use crate::providers::claude_code_wire::{AiClaudeCodeWireProcess, AiClaudeCodeWireTransport};
use crate::{AiProviderFailureCategory as Failure, ProviderError};

/// Far enough away that no test reaches it in real time. With the paused clock
/// a write that never finishes runs into it at once.
const DEADLINE: Duration = Duration::from_secs(3_600);

struct BlockingWriteTransport {
    init_sent: AtomicUsize,
    user_write_started: Arc<Notify>,
    writes_after_user: AtomicUsize,
    written: Mutex<Vec<Value>>,
    block_user_write: bool,
}

#[async_trait]
impl AiClaudeCodeWireTransport for BlockingWriteTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        let value: Value = serde_json::from_slice(&frame).map_err(|_| ProviderError::Rejected)?;
        if value["type"] == "control_request" && value["request"]["subtype"] == "initialize" {
            self.written.lock().await.push(value);
            self.init_sent.fetch_add(1, Ordering::SeqCst);
            return Ok(());
        }
        if value["type"] == "user" && self.block_user_write {
            self.user_write_started.notify_one();
            std::future::pending::<()>().await;
        }
        self.writes_after_user.fetch_add(1, Ordering::SeqCst);
        self.written.lock().await.push(value);
        Ok(())
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        Ok(ndjson(&golden_init_response("init-1")))
    }
}

#[tokio::test(start_paused = true)]
async fn expired_in_flight_resolved_write_poisons_fence_and_refuses_interrupt() {
    let registration = Arc::new(
        golden_registration("claude-fence", vec![], false)
            .with_resolved_entity_reference_delivery(Duration::from_secs(5))
            .unwrap(),
    );
    let transport = Arc::new(BlockingWriteTransport {
        init_sent: AtomicUsize::new(0),
        user_write_started: Arc::new(Notify::new()),
        writes_after_user: AtomicUsize::new(0),
        written: Mutex::new(Vec::new()),
        block_user_write: true,
    });
    let process = AiClaudeCodeWireProcess::new(registration, transport.clone()).unwrap();
    process.initialize().await.unwrap();

    // The deadline passes while the resolved write is blocked in-flight.
    let input = AiClaudeCodePromptInput::for_test(
        vec![(
            r#"{"unavailable":true}"#.to_owned(),
            Some(r#"{"secret":"resolved-entity-data"}"#.to_owned()),
        )],
        Some(Instant::now() + DEADLINE),
    );

    let err = process
        .prompt_dispatch(input, None)
        .await
        .err()
        .expect("expired in-flight resolved write must fail");
    assert_eq!(err.safe_category(), Failure::Timeout);
    assert!(process.dispatch_started());
    assert!(process.fence.is_poisoned());

    // Even `interrupt` MUST be refused once the fence is poisoned.
    let interrupt_err = process
        .interrupt()
        .await
        .expect_err("poisoned fence must refuse interrupt");
    assert_eq!(interrupt_err.safe_category(), Failure::ProtocolViolation);
    assert_eq!(transport.writes_after_user.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn dropped_in_flight_resolved_write_future_poisons_fence_and_refuses_interrupt() {
    let registration = Arc::new(
        golden_registration("claude-drop-fence", vec![], false)
            .with_resolved_entity_reference_delivery(Duration::from_secs(30))
            .unwrap(),
    );
    let user_write_started = Arc::new(Notify::new());
    let transport = Arc::new(BlockingWriteTransport {
        init_sent: AtomicUsize::new(0),
        user_write_started: user_write_started.clone(),
        writes_after_user: AtomicUsize::new(0),
        written: Mutex::new(Vec::new()),
        block_user_write: true,
    });
    let process = Arc::new(AiClaudeCodeWireProcess::new(registration, transport.clone()).unwrap());
    process.initialize().await.unwrap();

    let input = AiClaudeCodePromptInput::for_test(
        vec![(
            r#"{"unavailable":true}"#.to_owned(),
            Some(r#"{"secret":"resolved-drop-test"}"#.to_owned()),
        )],
        Some(Instant::now() + Duration::from_secs(30)),
    );
    let process_clone = process.clone();
    let handle = tokio::spawn(async move { process_clone.prompt_dispatch(input, None).await });
    user_write_started.notified().await;
    handle.abort();
    let _ = handle.await;

    assert!(process.fence.is_poisoned());
    let interrupt_err = process
        .interrupt()
        .await
        .expect_err("dropped resolved write must poison fence and refuse interrupt");
    assert_eq!(interrupt_err.safe_category(), Failure::ProtocolViolation);
    assert_eq!(transport.writes_after_user.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stale_before_write_falls_back_to_unavailable_marker_without_poisoning() {
    let registration = Arc::new(
        golden_registration("claude-stale-marker", vec![], false)
            .with_resolved_entity_reference_delivery(Duration::from_secs(5))
            .unwrap(),
    );
    let transport = Arc::new(BlockingWriteTransport {
        init_sent: AtomicUsize::new(0),
        user_write_started: Arc::new(Notify::new()),
        writes_after_user: AtomicUsize::new(0),
        written: Mutex::new(Vec::new()),
        block_user_write: false,
    });
    let process = AiClaudeCodeWireProcess::new(registration, transport.clone()).unwrap();
    process.initialize().await.unwrap();

    // Already expired before prompt_dispatch runs.
    let input = AiClaudeCodePromptInput::for_test(
        vec![(
            r#"{"unavailable":true}"#.to_owned(),
            Some(r#"{"secret":"must-not-be-sent"}"#.to_owned()),
        )],
        Some(Instant::now() - Duration::from_secs(1)),
    );
    let _stream = process
        .prompt_dispatch(input, None)
        .await
        .expect("stale before write should send marker frame");
    assert!(!process.fence.is_poisoned());
    let written = transport.written.lock().await;
    let user_frame = written.iter().find(|v| v["type"] == "user").unwrap();
    let serialized = serde_json::to_string(user_frame).unwrap();
    assert!(serialized.contains("unavailable"));
    assert!(!serialized.contains("must-not-be-sent"));
}

#[tokio::test(start_paused = true)]
async fn late_blocking_single_poll_ready_ok_after_deadline_poisons_fence_and_refuses_interrupt() {
    struct LateSinglePollTransport {
        writes_after_user: AtomicUsize,
    }

    #[async_trait]
    impl AiClaudeCodeWireTransport for LateSinglePollTransport {
        async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
            let value: Value =
                serde_json::from_slice(&frame).map_err(|_| ProviderError::Rejected)?;
            if value["type"] == "control_request" && value["request"]["subtype"] == "initialize" {
                return Ok(());
            }
            if value["type"] == "user" {
                // Simulate a single blocking poll that spans past the freshness deadline
                // before returning Poll::Ready(Ok(())).
                let mut late = std::pin::pin!(tokio::time::advance(DEADLINE * 2));
                std::future::poll_fn(|context| {
                    let _ = late.as_mut().poll(context);
                    std::task::Poll::Ready(Ok(()))
                })
                .await
            } else {
                self.writes_after_user.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        }

        async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
            Ok(ndjson(&golden_init_response("init-1")))
        }
    }

    let registration = Arc::new(
        golden_registration("claude-late-poll-fence", vec![], false)
            .with_resolved_entity_reference_delivery(Duration::from_secs(5))
            .unwrap(),
    );
    let transport = Arc::new(LateSinglePollTransport {
        writes_after_user: AtomicUsize::new(0),
    });
    let process = AiClaudeCodeWireProcess::new(registration, transport.clone()).unwrap();
    process.initialize().await.unwrap();

    // The only poll ends after the deadline -> must be treated as abandoned & poisoned!
    let input = AiClaudeCodePromptInput::for_test(
        vec![(
            r#"{"unavailable":true}"#.to_owned(),
            Some(r#"{"secret":"late-poll-secret"}"#.to_owned()),
        )],
        Some(Instant::now() + DEADLINE),
    );
    let err = process
        .prompt_dispatch(input, None)
        .await
        .err()
        .expect("late Ready(Ok) past deadline must fail as abandoned");
    assert_eq!(err.safe_category(), Failure::Timeout);
    assert!(process.dispatch_started());
    assert!(
        process.fence.is_poisoned(),
        "late Ready(Ok) after deadline must poison the write fence"
    );

    let interrupt_err = process
        .interrupt()
        .await
        .expect_err("poisoned fence after late Ready(Ok) must refuse interrupt");
    assert_eq!(interrupt_err.safe_category(), Failure::ProtocolViolation);
    assert_eq!(transport.writes_after_user.load(Ordering::SeqCst), 0);
}
