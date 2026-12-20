//! Nonblocking stdio for an already owned child. This module cannot launch one.

use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::process::{ChildStderr, ChildStdin, ChildStdout};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::Mutex as AsyncMutex;

use super::{
    AcpWireTransport, AntigravityKillHandle, Failure, LaunchedAntigravityProcess,
    MAX_STDERR_DRAIN_BYTES, ProviderError, drain_stderr_bounded,
};
use crate::providers::acp::{ACP_MAX_FRAME_BYTES, classified};

const CHUNK: usize = 8192;
const RETRY: Duration = Duration::from_millis(1);

impl LaunchedAntigravityProcess {
    /// The verified launcher must transfer exclusive ownership of the pipes
    /// and synchronous group terminator while still holding the user lease.
    /// Only the returned kill handle should be used after this point.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "pending verified descriptor launch")
    )]
    pub(super) fn from_stdio(
        stdin: ChildStdin,
        stdout: ChildStdout,
        stderr: ChildStderr,
        kill: Arc<dyn AntigravityKillHandle>,
        frame_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        if frame_timeout.is_zero()
            || frame_timeout > Duration::from_secs(3600)
            || rustix::io::ioctl_fionbio(&stdin, true).is_err()
            || rustix::io::ioctl_fionbio(&stdout, true).is_err()
            || rustix::io::ioctl_fionbio(&stderr, true).is_err()
        {
            kill.terminate();
            return Err(classified(Failure::TransportUnavailable));
        }

        let process = Arc::new(Process(Mutex::new(State {
            kill,
            stderr: Some(stderr),
            remaining: MAX_STDERR_DRAIN_BYTES,
            terminal: None,
        })));
        // Keep draining even during idle periods or stalled broker calls.
        // The thread never waits for pipe EOF, including during teardown.
        let monitor = process.clone();
        let worker = thread::Builder::new()
            .spawn(move || {
                while let Ok(true) = monitor.checked(|state| Ok(state.stderr.is_some())) {
                    thread::park_timeout(Duration::from_millis(5));
                }
            })
            .map_err(|_| {
                process.terminate();
                classified(Failure::TransportUnavailable)
            })?;
        Ok(Self {
            transport: Arc::new(StdioTransport {
                process: process.clone(),
                worker: Some(worker),
                input: AsyncMutex::new(stdin),
                output: AsyncMutex::new(Frames {
                    reader: BufReader::with_capacity(CHUNK, stdout),
                    partial: Vec::new(),
                }),
                frame_timeout,
            }),
            kill: process,
        })
    }
}

// Serialize each nonblocking syscall with stderr accounting and shutdown.
// No async lock acquisition or pipe wait inside this critical section.
// Observers of termination must also wait for synchronous reaping to finish.
struct Process(Mutex<State>);

struct State {
    kill: Arc<dyn AntigravityKillHandle>,
    stderr: Option<ChildStderr>,
    remaining: usize,
    terminal: Option<Failure>,
}

impl State {
    fn stop(&mut self, reason: Failure) -> Failure {
        if let Some(previous) = self.terminal {
            return previous;
        }
        self.terminal = Some(reason);
        self.stderr = None;
        if !self.kill.is_killed() {
            self.kill.terminate();
        }
        reason
    }

    fn check(&mut self) -> Result<(), Failure> {
        if let Some(reason) = self.terminal {
            return Err(reason);
        }
        if self.kill.is_killed() {
            return Err(Failure::Cancellation);
        }
        if let Some(stderr) = &mut self.stderr
            && drain_stderr_bounded(stderr, &mut self.remaining)?
        {
            self.stderr = None;
        }
        Ok(())
    }
}

impl Process {
    fn checked<T>(
        &self,
        op: impl FnOnce(&State) -> Result<T, Failure>,
    ) -> Result<T, ProviderError> {
        let mut state = self
            .0
            .lock()
            .map_err(|error| classified(error.into_inner().stop(Failure::TransportUnavailable)))?;
        state
            .check()
            .and_then(|()| op(&state))
            .map_err(|reason| classified(state.stop(reason)))
    }
}

impl AntigravityKillHandle for Process {
    fn terminate(&self) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop(Failure::Cancellation);
    }

    fn is_killed(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .terminal
            .is_some()
    }
}

struct StdioTransport {
    process: Arc<Process>,
    worker: Option<JoinHandle<()>>,
    input: AsyncMutex<ChildStdin>,
    output: AsyncMutex<Frames>,
    frame_timeout: Duration,
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        self.process.terminate();
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

// The session's FencedTransport poisons every interrupted write. Also stop
// reads and the process itself before the outer fence releases its writer.
struct PendingWrite<'a>(Option<&'a Process>);

impl Drop for PendingWrite<'_> {
    fn drop(&mut self) {
        if let Some(process) = self.0 {
            process.terminate();
        }
    }
}

struct Frames {
    reader: BufReader<ChildStdout>,
    partial: Vec<u8>,
}

enum Step<T> {
    Blocked,
    Progress,
    Complete(T),
}

fn io_error<T>(error: std::io::Error) -> Result<Step<T>, Failure> {
    match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::Interrupted => Ok(Step::Blocked),
        _ => Err(Failure::TransportUnavailable),
    }
}

impl Frames {
    fn next(&mut self) -> Result<Step<Vec<u8>>, Failure> {
        let bytes = match self.reader.fill_buf() {
            Ok([]) if self.partial.is_empty() => return Err(Failure::ProcessExit),
            Ok([]) => return Err(Failure::ProtocolViolation),
            Ok(bytes) => bytes,
            Err(error) => return io_error(error),
        };
        let newline = bytes.iter().position(|b| *b == b'\n');
        let n = newline.map_or(bytes.len(), |i| i + 1);
        let remaining = ACP_MAX_FRAME_BYTES - self.partial.len();
        if n > remaining || (n == remaining && newline.is_none()) {
            return Err(Failure::ProtocolFrameLimit);
        }
        // Clamp geometric growth even for irregular short reads. The LF
        // counts against the cap. No peer-supplied length drives allocation.
        let needed = self.partial.len() + n;
        if needed > self.partial.capacity() {
            let target = needed.next_power_of_two().min(ACP_MAX_FRAME_BYTES);
            self.partial
                .try_reserve_exact(target - self.partial.len())
                .map_err(|_| Failure::ProtocolFrameLimit)?;
        }
        self.partial.extend_from_slice(&bytes[..n]);
        self.reader.consume(n);
        if newline.is_none() {
            return Ok(Step::Progress);
        }
        Ok(Step::Complete(std::mem::take(&mut self.partial)))
    }
}

fn validate(frame: &[u8]) -> Result<(), Failure> {
    if frame.len() > ACP_MAX_FRAME_BYTES {
        return Err(Failure::ProtocolFrameLimit);
    }
    let payload = frame
        .strip_suffix(b"\n")
        .ok_or(Failure::ProtocolViolation)?;
    if payload.contains(&b'\n')
        || payload.trim_ascii().is_empty()
        || std::str::from_utf8(payload).is_err()
    {
        return Err(Failure::ProtocolViolation);
    }
    // JSON syntax, duplicate keys, RPC shape and cumulative limits belong
    // to AcpWireCounters::read_strict_rpc_frame.
    Ok(())
}

impl StdioTransport {
    async fn lock_until<'a, T>(
        &self,
        lock: &'a AsyncMutex<T>,
        deadline: Instant,
    ) -> Result<tokio::sync::MutexGuard<'a, T>, ProviderError> {
        match tokio::time::timeout_at(deadline.into(), lock.lock()).await {
            Ok(guard) => Ok(guard),
            Err(_) => self.process.checked(|_| Err(Failure::Timeout)),
        }
    }

    async fn transfer<T>(
        &self,
        deadline: Instant,
        mut step: impl FnMut() -> Result<Step<T>, Failure>,
    ) -> Result<T, ProviderError> {
        loop {
            match self.process.checked(|_| {
                if Instant::now() >= deadline {
                    return Err(Failure::Timeout);
                }
                step()
            })? {
                Step::Blocked => tokio::time::sleep(RETRY).await,
                Step::Progress => tokio::task::yield_now().await,
                Step::Complete(value) => return Ok(value),
            }
        }
    }
}

#[async_trait]
impl AcpWireTransport for StdioTransport {
    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        let deadline = Instant::now() + self.frame_timeout;
        let mut output = self.lock_until(&self.output, deadline).await?;
        // Both the partial line and any read-ahead belong to the transport.
        // There is no suspension between taking a complete line and return.
        let frame = self.transfer(deadline, || output.next()).await?;
        let validation = validate(&frame);
        self.process.checked(|_| {
            validation?;
            if Instant::now() >= deadline {
                return Err(Failure::Timeout);
            }
            Ok(frame)
        })
    }

    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        let deadline = Instant::now() + self.frame_timeout;
        let mut guard = PendingWrite(Some(&self.process));
        let validation = validate(&frame);
        self.process.checked(|_| validation)?;
        let mut input = self.lock_until(&self.input, deadline).await?;
        let mut rest = frame.as_slice();
        self.transfer(deadline, || {
            match input.write(&rest[..rest.len().min(CHUNK)]) {
                Ok(0) => Err(Failure::TransportUnavailable),
                Ok(n) => {
                    rest = &rest[n..];
                    if rest.is_empty() {
                        Ok(Step::Complete(()))
                    } else {
                        Ok(Step::Progress)
                    }
                }
                Err(error) => io_error(error),
            }
        })
        .await?;
        self.process.checked(|_| {
            if Instant::now() >= deadline {
                Err(Failure::Timeout)
            } else {
                Ok(())
            }
        })?;
        guard.0 = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
