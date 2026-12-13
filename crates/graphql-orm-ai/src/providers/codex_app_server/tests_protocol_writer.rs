//! Turn writer and entity-reference dispatch tests.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::stream;
use serde_json::{Value, json};
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;

use super::protocol_writer::BEFORE_CODEX_TURN_WRITE;
use super::tests::{
    Counters, FakeFactory, initialized_protocol_actor, registration, thread_started_notification,
    turn,
};
use super::turn_input::{ResolvedTurnInput, TurnWriteScope};
use super::{
    AiCodexAppServerLaunchedProcess, AiCodexAppServerProtocolActor,
    AiCodexAppServerRunProcessFactory, AiCodexAppServerTurnDispatch, AiCodexAppServerWriter,
};
use crate::{AiProviderRunCloseReason, ProviderError, ProviderEventStream};

async fn reference_dispatch_fixture() -> (
    Arc<Counters>,
    Arc<AiCodexAppServerLaunchedProcess>,
    AiCodexAppServerProtocolActor,
    AiCodexAppServerTurnDispatch,
) {
    let counters = Arc::new(Counters::new());
    let process = Arc::new(
        FakeFactory {
            counters: counters.clone(),
        }
        .launch(registration("0.148.0"))
        .await
        .unwrap(),
    );
    let mut input = turn();
    input.input[0] = "unavailable-marker".to_owned();
    let mut actor = initialized_protocol_actor();
    actor.start_fresh_thread(&input).unwrap();
    actor
        .accept(br#"{"id":2,"result":{"thread":{"id":"thread-1"}}}"#)
        .unwrap();
    actor
        .accept(&thread_started_notification("thread-1"))
        .unwrap();
    let dispatch = AiCodexAppServerTurnDispatch {
        input,
        resolved: Some(ResolvedTurnInput {
            deadline: std::time::Instant::now() + Duration::from_secs(30),
            replacements: vec![(0, "test resolved value".to_owned())],
        }),
        scope: None,
    };
    (counters, process, actor, dispatch)
}

struct CodexFlushProbe {
    bytes: Vec<u8>,
    process: Option<Arc<AiCodexAppServerLaunchedProcess>>,
}

impl AsyncWrite for CodexFlushProbe {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.bytes.extend_from_slice(bytes);
        std::task::Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        assert!(self.bytes.ends_with(b"\n"));
        if let Some(process) = &self.process {
            process.force_kill();
            std::task::Poll::Ready(Ok(()))
        } else {
            std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn codex_unscoped_flush_failure_poisons_writer_and_retires_request_id() {
    let (_, _, mut actor, dispatch) = reference_dispatch_fixture().await;
    let marker = dispatch.turn_input().clone();
    let writer = AiCodexAppServerWriter::new(CodexFlushProbe {
        bytes: Vec::new(),
        process: None,
    });
    assert!(matches!(
        actor
            .write_turn("thread-1", marker.clone().into(), &writer)
            .await,
        Err(ProviderError::Rejected)
    ));
    let stale_id = {
        let state = writer.state.lock().await;
        assert!(state.poisoned);
        serde_json::from_slice::<Value>(&state.writer.bytes).unwrap()["id"].clone()
    };
    assert!(actor.pending.is_empty());
    assert!(actor.pending_turn_thread_id.is_none());
    assert!(matches!(
        actor
            .write_turn("thread-1", marker.clone().into(), &writer)
            .await,
        Err(ProviderError::Rejected)
    ));
    let retry = actor.start_turn("thread-1", &marker).unwrap();
    let retry_id = serde_json::from_slice::<Value>(&retry).unwrap()["id"]
        .as_u64()
        .unwrap();
    assert!(retry_id > stale_id.as_u64().unwrap());
    let stale = json!({"id": stale_id, "result": {"turn": {"id": "stale"}}});
    assert!(matches!(
        actor.accept(stale.to_string().as_bytes()),
        Err(ProviderError::Rejected)
    ));
}

#[tokio::test]
async fn codex_kill_during_flush_poisons_writer_and_leaves_no_pending_turn() {
    let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
    let writer = AiCodexAppServerWriter::new(CodexFlushProbe {
        bytes: Vec::new(),
        process: Some(process.clone()),
    });
    let result = process
        .with_turn_dispatch(dispatch, |dispatch| async {
            actor.write_turn("thread-1", dispatch, &writer).await?;
            Ok(Box::pin(stream::empty()) as ProviderEventStream)
        })
        .await;
    assert!(matches!(result, Err(ProviderError::Rejected)));
    let state = writer.state.lock().await;
    assert!(state.poisoned);
    assert!(!state.writer.bytes.is_empty());
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    assert!(actor.pending.is_empty());
    assert!(actor.pending_turn_thread_id.is_none());
}

#[tokio::test]
async fn codex_rechecks_scope_and_kill_before_resolved_and_marker_writes() {
    use tokio::io::AsyncReadExt;

    for expired in [false, true] {
        for kill in [false, true] {
            let (_, process, mut actor, mut dispatch) = reference_dispatch_fixture().await;
            let (active, ended) = oneshot::channel();
            dispatch.scope = Some(TurnWriteScope {
                ended,
                process: Arc::downgrade(&process),
            });
            if expired {
                dispatch.resolved.as_mut().unwrap().deadline = std::time::Instant::now();
            }
            let launched = process.clone();
            BEFORE_CODEX_TURN_WRITE.set(Some(Box::new(move || {
                if kill {
                    launched.force_kill();
                    Some(active)
                } else {
                    drop(active);
                    None
                }
            })));
            // Keep the scope open in the kill case so the kill check is exercised on its own.
            let (transport, mut reader) = tokio::io::duplex(4096);
            let writer = AiCodexAppServerWriter::new(transport);
            let marker = dispatch.turn_input().clone();
            let result = actor.write_turn("thread-1", dispatch, &writer).await;
            assert_eq!(actor.next_id, 4, "expired={expired}, kill={kill}");
            assert!(actor.pending.is_empty());
            assert!(actor.pending_turn_thread_id.is_none());
            assert!(matches!(result, Err(ProviderError::Rejected)));
            assert!(!writer.state.lock().await.poisoned);
            let mut byte = [0];
            assert!(
                tokio::time::timeout(Duration::from_millis(10), reader.read_exact(&mut byte))
                    .await
                    .is_err()
            );
            actor.start_turn("thread-1", &marker).unwrap();
        }
    }
}

#[tokio::test]
async fn codex_resolution_expires_while_waiting_for_the_writer_lock() {
    use tokio::io::AsyncReadExt;

    let (counters, process, mut actor, mut dispatch) = reference_dispatch_fixture().await;
    let (transport, mut reader) = tokio::io::duplex(4096);
    let writer = AiCodexAppServerWriter::new(transport);
    let lock = writer.state.lock().await;
    let queued = Arc::new(tokio::sync::Notify::new());
    let queued_tx = queued.clone();
    // Give the turn plenty of time to enter `write_turn` and queue on the
    // writer lock before expiry, then hold the lock past the deadline.
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    dispatch.resolved.as_mut().unwrap().deadline = deadline;
    let (result, ()) = tokio::join!(
        process.with_turn_dispatch(dispatch, |dispatch| async {
            queued_tx.notify_one();
            actor.write_turn("thread-1", dispatch, &writer).await?;
            Ok(Box::pin(stream::empty()) as ProviderEventStream)
        }),
        async {
            queued.notified().await;
            tokio::task::yield_now().await;
            tokio::time::sleep_until(
                tokio::time::Instant::from_std(deadline) + Duration::from_millis(20),
            )
            .await;
            drop(lock);
        },
    );
    drop(result.unwrap());
    let mut bytes = vec![0; 4096];
    let count = reader.read(&mut bytes).await.unwrap();
    let sent = std::str::from_utf8(&bytes[..count]).unwrap();
    assert!(sent.contains("unavailable-marker"));
    assert!(!sent.contains("test resolved value"));
    assert!(!writer.state.lock().await.poisoned);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn abandoned_codex_write_poisons_and_kills_before_another_write() {
    use tokio::io::AsyncReadExt;

    let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
    let (transport, mut reader) = tokio::io::duplex(1);
    let writer = AiCodexAppServerWriter::new(transport);
    {
        let turn = process.with_turn_dispatch(dispatch, |dispatch| async {
            actor.write_turn("thread-1", dispatch, &writer).await?;
            Ok(Box::pin(stream::empty()) as ProviderEventStream)
        });
        let mut turn = std::pin::pin!(turn);
        let mut byte = [0];
        tokio::select! {
            biased;
            _ = &mut turn => panic!("the full resolved frame cannot fit in the pipe"),
            result = reader.read_exact(&mut byte) => assert_eq!(result.unwrap(), 1),
        }
    }
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    assert!(matches!(
        writer.write_frame(b"do not flush").await,
        Err(ProviderError::Rejected)
    ));
    process
        .shutdown(AiProviderRunCloseReason::ProtocolViolation)
        .await
        .unwrap();
    assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn failed_codex_start_cannot_reuse_dispatch_but_can_encode_marker_clone() {
    let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
    let marker = dispatch.turn_input().clone();
    let mut saved = None;
    let result = process
        .with_turn_dispatch(dispatch, |dispatch| {
            saved = Some(dispatch);
            std::future::ready(Err(ProviderError::Rejected))
        })
        .await;
    assert!(matches!(result, Err(ProviderError::Rejected)));
    let writer = AiCodexAppServerWriter::new(tokio::io::sink());
    assert!(matches!(
        actor.write_turn("thread-1", saved.unwrap(), &writer).await,
        Err(ProviderError::Rejected)
    ));
    let frame = actor.start_turn("thread-1", &marker).unwrap();
    let encoded = std::str::from_utf8(&frame).unwrap();
    assert!(encoded.contains("unavailable-marker"));
    assert!(!encoded.contains("test resolved value"));
    assert_eq!(serde_json::from_slice::<Value>(&frame).unwrap()["id"], 3);
    assert!(!writer.state.lock().await.poisoned);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn timed_out_codex_start_cannot_write_its_dispatch_later() {
    let (counters, process, mut actor, dispatch) = reference_dispatch_fixture().await;
    let mut saved = None;
    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_tx = entered.clone();
    // Drop the start call only once the callback has captured the dispatch and
    // is hanging. The deadline only stops a hung test run.
    tokio::time::timeout(Duration::from_secs(60), async {
        tokio::select! {
            biased;
            _ = process.with_turn_dispatch(dispatch, |dispatch| {
                saved = Some(dispatch);
                entered_tx.notify_one();
                std::future::pending()
            }) => panic!("pending start never completes"),
            () = entered.notified() => {}
        }
    })
    .await
    .expect("start callback captures the dispatch before cancellation");
    let writer = AiCodexAppServerWriter::new(tokio::io::sink());
    assert!(matches!(
        actor.write_turn("thread-1", saved.unwrap(), &writer).await,
        Err(ProviderError::Rejected)
    ));
    assert!(!writer.state.lock().await.poisoned);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
}
