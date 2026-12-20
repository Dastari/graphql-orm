//! Cancellation-safe version check for an already hash-verified executable.

use std::io::{ErrorKind, Read};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

use super::{AiProviderLaunchRefusal, ProviderError, kill_process_group};

const MAX_VERSION_STDOUT_BYTES: usize = 128;
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_FAILED: ProviderError =
    ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed);
const UNREADABLE: ProviderError =
    ProviderError::LaunchRefused(AiProviderLaunchRefusal::VersionUnreadable);

#[derive(Default)]
struct ProbeState {
    cancelled: AtomicBool,
    running: Mutex<()>,
}

// The launch future owns this guard. A queued blocking task cannot be
// cancelled reliably by dropping its JoinHandle. Fence spawn under the same
// lock held through child cleanup, without waiting on a queued task.
struct CancelProbe(Arc<ProbeState>);

impl Drop for CancelProbe {
    fn drop(&mut self) {
        self.0.cancelled.store(true, Ordering::Release);
        drop(self.0.running.lock());
    }
}

pub(super) async fn run(mut command: Command, expected: &'static str) -> Result<(), ProviderError> {
    command.process_group(0);
    let state = Arc::new(ProbeState::default());
    let _guard = CancelProbe(Arc::clone(&state));
    tokio::task::spawn_blocking(move || {
        let _running = state.running.lock().map_err(|_| PROBE_FAILED)?;
        if state.cancelled.load(Ordering::Acquire) {
            return Err(ProviderError::Cancelled);
        }
        let mut probe = Probe(command.spawn().map_err(|_| PROBE_FAILED)?);
        probe.check(expected, &state.cancelled)
    })
    .await
    .map_err(|_| PROBE_FAILED)?
}

struct Probe(Child);

impl Probe {
    fn check(&mut self, expected: &str, cancelled: &AtomicBool) -> Result<(), ProviderError> {
        let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;
        let pid = Pid::from_child(&self.0);
        let stdout = self.0.stdout.as_mut().ok_or(PROBE_FAILED)?;
        rustix::io::ioctl_fionbio(&*stdout, true).map_err(|_| PROBE_FAILED)?;
        let mut bytes = [0; MAX_VERSION_STDOUT_BYTES + 1];
        let mut len = 0;
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(ProviderError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(PROBE_FAILED);
            }
            match stdout.read(&mut bytes[len..]) {
                Ok(0) => {
                    // Observe exit without reaping. Keep the group leader's PID
                    // reserved until Drop has signalled the entire group.
                    let options =
                        WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
                    if let Some(status) =
                        waitid(WaitId::Pid(pid), options).map_err(|_| PROBE_FAILED)?
                    {
                        if status.exit_status() != Some(0) {
                            return Err(PROBE_FAILED);
                        }
                        break;
                    }
                }
                Ok(n) => {
                    len += n;
                    if len > MAX_VERSION_STDOUT_BYTES {
                        return Err(UNREADABLE);
                    }
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(PROBE_FAILED),
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let text = std::str::from_utf8(&bytes[..len]).map_err(|_| UNREADABLE)?;
        let line = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
        if line != expected {
            return Err(UNREADABLE);
        }
        Ok(())
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        kill_process_group(Pid::from_child(&self.0));
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
