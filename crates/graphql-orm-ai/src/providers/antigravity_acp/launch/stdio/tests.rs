//! Synthetic pipes and test-owned children only. No vendor executable.

use std::io::{PipeReader, PipeWriter, Read, pipe};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::entity_references::ResolvedWrite;
use crate::providers::acp::{AcpWireCounters, FencedTransport};

#[derive(Default)]
struct Spy(AtomicUsize);

impl AntigravityKillHandle for Spy {
    fn terminate(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn is_killed(&self) -> bool {
        self.0.load(Ordering::SeqCst) != 0
    }
}

struct Peer {
    input: PipeReader,
    output: PipeWriter,
    error: PipeWriter,
    spy: Arc<Spy>,
}

fn pipes(timeout: Duration) -> (LaunchedAntigravityProcess, Peer) {
    let (input, stdin) = pipe().unwrap();
    let (stdout, output) = pipe().unwrap();
    let (stderr, error) = pipe().unwrap();
    let spy = Arc::new(Spy::default());
    let launched = LaunchedAntigravityProcess::from_stdio(
        OwnedFd::from(stdin).into(),
        OwnedFd::from(stdout).into(),
        OwnedFd::from(stderr).into(),
        spy.clone(),
        timeout,
    )
    .unwrap();
    (
        launched,
        Peer {
            input,
            output,
            error,
            spy,
        },
    )
}

const TIMEOUT: Duration = Duration::from_secs(10);

async fn refused(process: &LaunchedAntigravityProcess, reason: Failure) {
    for error in [
        process.transport.read_frame().await.unwrap_err(),
        process
            .transport
            .write_frame(b"cancel\n".to_vec())
            .await
            .unwrap_err(),
    ] {
        assert_eq!(error.safe_category(), reason);
        assert!(!format!("{error:?} {error}").contains("PRIVATE"));
    }
    assert!(process.kill.is_killed());
}

#[tokio::test]
async fn cancelled_reads_keep_consumed_prefix_and_buffered_suffix() {
    let (process, mut peer) = pipes(TIMEOUT);
    for chunk in [b"sp", b"li"] {
        peer.output.write_all(chunk).unwrap();
        let mut pending = process.transport.read_frame();
        assert!(futures::poll!(&mut pending).is_pending());
    }
    peer.output.write_all(b"t\r\nsecond\nthird").unwrap();
    assert_eq!(process.transport.read_frame().await.unwrap(), b"split\r\n");
    assert_eq!(process.transport.read_frame().await.unwrap(), b"second\n");
    drop(peer.output);
    refused(&process, Failure::ProtocolViolation).await;
    drop(process);
    assert_eq!(peer.spy.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn malformed_lines_eof_and_broken_stdin_are_terminal() {
    for bytes in [
        b"\nvalid\n".as_slice(),
        b" \r\n",
        b"PRIVATE\xff\nnext\n",
        b"PRIVATE",
    ] {
        let (process, mut peer) = pipes(TIMEOUT);
        peer.output.write_all(bytes).unwrap();
        drop(peer.output);
        refused(&process, Failure::ProtocolViolation).await;
    }
    let (process, peer) = pipes(TIMEOUT);
    drop(peer.output);
    refused(&process, Failure::ProcessExit).await;

    let (process, peer) = pipes(TIMEOUT);
    drop(peer.input);
    assert!(
        process
            .transport
            .write_frame(b"PRIVATE\n".to_vec())
            .await
            .is_err()
    );
    refused(&process, Failure::TransportUnavailable).await;

    let (process, mut peer) = pipes(TIMEOUT);
    peer.output
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"id\":2}\n")
        .unwrap();
    assert!(
        AcpWireCounters::default()
            .read_strict_rpc_frame(process.transport.as_ref())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn invalid_and_oversized_writes_emit_nothing_and_poison_the_fence() {
    for bytes in [
        b"PRIVATE".to_vec(),
        b"one\ntwo\n".to_vec(),
        vec![b'x'; ACP_MAX_FRAME_BYTES + 1],
    ] {
        let (process, mut peer) = pipes(TIMEOUT);
        let expected = if bytes.len() > ACP_MAX_FRAME_BYTES {
            Failure::ProtocolFrameLimit
        } else {
            Failure::ProtocolViolation
        };
        let fence = FencedTransport::new(process.transport.clone());
        assert_eq!(
            fence.write_fenced(bytes).await.unwrap_err().safe_category(),
            expected
        );
        assert!(fence.is_poisoned());
        refused(&process, expected).await;
        drop(fence);
        drop(process);
        assert_eq!(peer.input.read(&mut [0]).unwrap(), 0);
    }
}

#[tokio::test]
async fn oversized_input_refused_without_waiting_for_lf_or_eof() {
    let (process, peer) = pipes(TIMEOUT);
    let writer = thread::spawn(move || {
        let mut output = peer.output;
        for _ in 0..ACP_MAX_FRAME_BYTES / CHUNK {
            output.write_all(&[b'x'; CHUNK]).unwrap();
        }
        output // Keep writer open. Adding even just LF would exceed the cap.
    });
    refused(&process, Failure::ProtocolFrameLimit).await;
    drop(writer.join().unwrap());
}

#[tokio::test]
async fn resolved_expiry_before_poll_allows_only_the_fallback_marker() {
    let (process, mut peer) = pipes(TIMEOUT);
    let fence = FencedTransport::new(process.transport.clone());
    assert!(matches!(
        fence
            .write_resolved_frame(b"PRIVATE\n".to_vec(), Instant::now())
            .await,
        ResolvedWrite::NotStarted
    ));
    assert!(!fence.is_poisoned());
    assert!(!peer.spy.is_killed());
    fence.write_fenced(b"marker\n".to_vec()).await.unwrap();
    drop(fence);
    drop(process);
    let mut received = Vec::new();
    peer.input.read_to_end(&mut received).unwrap();
    assert_eq!(received, b"marker\n");
}

#[tokio::test]
async fn resolved_expiry_after_first_chunk_stops_all_followup_writes() {
    let (process, mut peer) = pipes(TIMEOUT);
    let fence = FencedTransport::new(process.transport.clone());
    let mut frame = vec![b'x'; CHUNK * 2];
    frame.push(b'\n');
    let deadline = Instant::now() + Duration::from_millis(250);
    {
        let mut write = std::pin::pin!(fence.write_resolved_frame(frame, deadline));
        assert!(futures::poll!(&mut write).is_pending());
        // Resume only after expiry, even if the pipe still has room.
        tokio::time::sleep_until(deadline.into()).await;
        assert!(matches!(write.await, ResolvedWrite::Abandoned));
    }
    assert!(fence.is_poisoned());
    assert_eq!(peer.spy.0.load(Ordering::SeqCst), 1);
    for followup in ["marker\n", "cancel\n", "close\n"] {
        assert!(
            fence
                .write_fenced(followup.as_bytes().to_vec())
                .await
                .is_err()
        );
    }
    drop(fence);
    drop(process);
    assert_eq!(peer.spy.0.load(Ordering::SeqCst), 1);
    let mut received = Vec::new();
    peer.input.read_to_end(&mut received).unwrap();
    assert!(!received.is_empty() && received.len() <= CHUNK);
    assert!(received.iter().all(|b| *b == b'x'));
}

#[tokio::test]
async fn cancelled_partial_write_suppresses_all_followup_bytes() {
    let (process, mut peer) = pipes(TIMEOUT);
    let fence = FencedTransport::new(process.transport.clone());
    let mut frame = vec![b'x'; ACP_MAX_FRAME_BYTES];
    *frame.last_mut().unwrap() = b'\n';
    {
        let mut write = std::pin::pin!(fence.write_fenced(frame));
        assert!(futures::poll!(&mut write).is_pending());
    }
    assert!(fence.is_poisoned());
    assert!(fence.write_fenced(b"close\n".to_vec()).await.is_err());
    refused(&process, Failure::Cancellation).await;
    drop(fence);
    drop(process);
    let mut received = Vec::new();
    peer.input.read_to_end(&mut received).unwrap();
    assert!(!received.is_empty() && received.len() <= CHUNK);
    assert!(received.iter().all(|b| *b == b'x'));
}

#[tokio::test(flavor = "current_thread")]
async fn stalled_pipes_leave_executor_live_and_expire() {
    for writing in [true, false] {
        let (process, _peer) = pipes(Duration::from_millis(80));
        let mut frame = vec![b'x'; ACP_MAX_FRAME_BYTES];
        *frame.last_mut().unwrap() = b'\n';
        let mut operation = std::pin::pin!(async {
            if writing {
                process.transport.write_frame(frame).await
            } else {
                process.transport.read_frame().await.map(drop)
            }
        });
        tokio::select! {
            biased;
            result = &mut operation => panic!("unexpected early completion {result:?}"),
            () = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
        assert_eq!(
            operation.await.unwrap_err().safe_category(),
            Failure::Timeout
        );
        refused(&process, Failure::Timeout).await;
    }
}

// A stopped monitor must fail the fixture even on pipes smaller than the
// stderr budget. A blocking writer could outlive the test runtime.
async fn send_stderr(
    writer: &mut PipeWriter,
    mut bytes: &[u8],
    timeout: Duration,
) -> Result<(), tokio::time::error::Elapsed> {
    rustix::io::ioctl_fionbio(&*writer, true).unwrap();
    tokio::time::timeout(timeout, async {
        while !bytes.is_empty() {
            match writer.write(bytes) {
                Ok(0) => panic!("stderr writer made no progress"),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    tokio::time::sleep(RETRY).await;
                }
                Err(e) => panic!("stderr write failed: {e}"),
            }
        }
    })
    .await
}

#[tokio::test]
async fn stderr_fixture_times_out_without_a_drainer() {
    let (_reader, mut writer) = pipe().unwrap();
    let payload = vec![b'e'; ACP_MAX_FRAME_BYTES];
    assert!(
        send_stderr(&mut writer, &payload, Duration::from_millis(50))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn idle_stderr_limit_then_one_more_byte_stops_buffered_delivery() {
    let (process, mut peer) = pipes(TIMEOUT);
    send_stderr(&mut peer.error, &[b'e'; MAX_STDERR_DRAIN_BYTES], TIMEOUT)
        .await
        .unwrap();
    peer.output.write_all(b"ok\nPRIVATE\n").unwrap();
    assert_eq!(process.transport.read_frame().await.unwrap(), b"ok\n");
    send_stderr(&mut peer.error, b"!", TIMEOUT).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !peer.spy.is_killed() {
            tokio::time::sleep(RETRY).await;
        }
    })
    .await
    .unwrap();
    refused(&process, Failure::ProtocolFrameLimit).await;
    drop(process);
    assert_eq!(peer.spy.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stderr_flood_interrupts_both_directions_and_poisons_fence() {
    let (process, mut peer) = pipes(TIMEOUT);
    let fence = FencedTransport::new(process.transport.clone());
    let mut frame = vec![b'x'; CHUNK * 4];
    frame.push(b'\n');
    let mut write = std::pin::pin!(fence.write_fenced(frame));
    let mut read = std::pin::pin!(fence.read_fenced());
    assert!(futures::poll!(&mut write).is_pending());
    assert!(futures::poll!(&mut read).is_pending());
    send_stderr(
        &mut peer.error,
        &[b'e'; MAX_STDERR_DRAIN_BYTES + 1],
        TIMEOUT,
    )
    .await
    .unwrap();
    peer.output.write_all(b"PRIVATE\n").unwrap();
    let (sent, received) = tokio::join!(write, read);
    for error in [sent.unwrap_err(), received.unwrap_err()] {
        assert_eq!(error.safe_category(), Failure::ProtocolFrameLimit);
    }
    assert!(fence.is_poisoned());
    assert_eq!(peer.spy.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn external_termination_blocks_buffered_replies_after_stderr_eof() {
    let (process, mut peer) = pipes(TIMEOUT);
    drop(peer.error);
    peer.output.write_all(b"ok\nPRIVATE\n").unwrap();
    assert_eq!(process.transport.read_frame().await.unwrap(), b"ok\n");
    process.kill.terminate();
    refused(&process, Failure::Cancellation).await;
    assert_eq!(peer.spy.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn stderr_error_and_setup_failure_are_closed() {
    for timeout in [TIMEOUT, Duration::ZERO] {
        let (_input, stdin) = pipe().unwrap();
        let (stdout, _output) = pipe().unwrap();
        let (_reader, write_only) = pipe().unwrap();
        let spy = Arc::new(Spy::default());
        let result = LaunchedAntigravityProcess::from_stdio(
            OwnedFd::from(stdin).into(),
            OwnedFd::from(stdout).into(),
            OwnedFd::from(write_only).into(),
            spy.clone(),
            timeout,
        );
        if timeout.is_zero() {
            assert!(result.is_err());
        } else {
            refused(&result.unwrap(), Failure::TransportUnavailable).await;
        }
        assert_eq!(spy.0.load(Ordering::SeqCst), 1);
    }
}

struct TestChild(Mutex<Option<Child>>);

impl AntigravityKillHandle for TestChild {
    fn terminate(&self) {
        let mut guard = self.0.lock().unwrap();
        if let Some(mut child) = guard.take() {
            super::super::kill_process_group(rustix::process::Pid::from_child(&child));
            child.wait().unwrap();
        }
    }

    fn is_killed(&self) -> bool {
        self.0.lock().unwrap().is_none()
    }
}

#[test]
fn exact_limit_round_trip_and_synchronous_reap_outside_runtime() {
    let mut child = Command::new("/bin/cat")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let (stdin, stdout, stderr) = (
        child.stdin.take().unwrap(),
        child.stdout.take().unwrap(),
        child.stderr.take().unwrap(),
    );
    let owner = Arc::new(TestChild(Mutex::new(Some(child))));
    let process = LaunchedAntigravityProcess::from_stdio(
        stdin,
        stdout,
        stderr,
        owner.clone(),
        Duration::from_secs(30),
    )
    .unwrap();
    let fence = FencedTransport::new(process.transport.clone());
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let mut frame = vec![b'x'; ACP_MAX_FRAME_BYTES];
            *frame.last_mut().unwrap() = b'\n';
            let ((), received) =
                tokio::try_join!(fence.write_fenced(frame.clone()), fence.read_fenced()).unwrap();
            assert_eq!(received.len(), ACP_MAX_FRAME_BYTES);
            assert!(received == frame);
        });
    drop(fence);
    assert!(!owner.is_killed());
    drop(process);
    assert!(owner.is_killed());
}
