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
        let mut probe = Probe(Some(command.spawn().map_err(|_| PROBE_FAILED)?));
        probe.check(expected, &state.cancelled)?;
        probe.cleanup()
    })
    .await
    .map_err(|_| PROBE_FAILED)?
}

// A host must leave reaping of this child to the launcher. WNOWAIT keeps
// the leader PID reserved until group teardown, but cannot exclude a host
// that concurrently waits on arbitrary children.
trait ProbeChild {
    fn observe_exit(&self) -> rustix::io::Result<Option<bool>>;
    fn terminate_and_reap(&mut self) -> std::io::Result<()>;
}

impl ProbeChild for Child {
    fn observe_exit(&self) -> rustix::io::Result<Option<bool>> {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        let pid = Pid::from_child(self);
        rustix::io::retry_on_intr(|| waitid(WaitId::Pid(pid), options))
            .map(|status| status.map(|s| s.exit_status() == Some(0)))
    }

    fn terminate_and_reap(&mut self) -> std::io::Result<()> {
        kill_process_group(Pid::from_child(self));
        let _ = self.kill();
        self.wait().map(|_| ())
    }
}

struct Probe<C: ProbeChild>(Option<C>);

impl<C: ProbeChild> Probe<C> {
    fn exited_at_eof(
        &mut self,
        deadline: Instant,
        now: impl FnOnce() -> Instant,
    ) -> Result<bool, ProviderError> {
        match self.0.as_ref().ok_or(PROBE_FAILED)?.observe_exit() {
            Ok(None) => Ok(false),
            // The worker may have been descheduled after the loop's time check.
            Ok(Some(true)) if now() < deadline => Ok(true),
            Ok(Some(_)) => Err(PROBE_FAILED),
            Err(_) => {
                // ECHILD means the numeric ID may already belong to someone
                // else. Never signal after losing evidence of ownership.
                self.0 = None;
                Err(PROBE_FAILED)
            }
        }
    }

    fn cleanup(&mut self) -> Result<(), ProviderError> {
        let mut child = self.0.take().ok_or(PROBE_FAILED)?;
        // Also check on cancellation and timeout, even if stdout never closed.
        child.observe_exit().map_err(|_| PROBE_FAILED)?;
        child.terminate_and_reap().map_err(|_| PROBE_FAILED)
    }
}

impl<C: ProbeChild> Drop for Probe<C> {
    fn drop(&mut self) {
        if self.0.is_some() {
            let _ = self.cleanup();
        }
    }
}

impl Probe<Child> {
    fn check(&mut self, expected: &str, cancelled: &AtomicBool) -> Result<(), ProviderError> {
        let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;
        let mut stdout = self
            .0
            .as_mut()
            .and_then(|c| c.stdout.take())
            .ok_or(PROBE_FAILED)?;
        rustix::io::ioctl_fionbio(&stdout, true).map_err(|_| PROBE_FAILED)?;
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
                    if self.exited_at_eof(deadline, Instant::now)? {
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
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct TestChild<'a> {
        status: &'a Cell<rustix::io::Result<Option<bool>>>,
        signals: &'a Cell<usize>,
    }

    impl ProbeChild for TestChild<'_> {
        fn observe_exit(&self) -> rustix::io::Result<Option<bool>> {
            self.status.get()
        }
        fn terminate_and_reap(&mut self) -> std::io::Result<()> {
            self.signals.set(self.signals.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn lost_child_ownership_disarms_signals_with_or_without_eof() {
        let signals = Cell::new(0);
        let status = Cell::new(Err(rustix::io::Errno::CHILD));
        let child = || {
            Probe(Some(TestChild {
                status: &status,
                signals: &signals,
            }))
        };
        let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;

        // An inherited writer keeps the pipe open through cancellation.
        drop(child());
        assert_eq!(signals.get(), 0);

        let mut probe = child();
        assert!(probe.exited_at_eof(deadline, Instant::now).is_err());
        // A later observation must not re-arm a PID that has been recycled.
        status.set(Ok(None));
        drop(probe);
        assert_eq!(signals.get(), 0);

        status.set(Ok(Some(true)));
        let mut probe = child();
        assert!(probe.exited_at_eof(deadline, Instant::now).unwrap());
        status.set(Err(rustix::io::Errno::CHILD));
        assert!(probe.cleanup().is_err());
        drop(probe);
        assert_eq!(signals.get(), 0);
    }

    #[test]
    fn successful_status_must_be_observed_before_deadline() {
        let signals = Cell::new(0);
        let status = Cell::new(Ok(Some(true)));
        let mut probe = Probe(Some(TestChild {
            status: &status,
            signals: &signals,
        }));
        let start = Instant::now();
        let deadline = start + VERSION_PROBE_TIMEOUT;
        assert!(probe.exited_at_eof(deadline, || start).unwrap());
        assert!(probe.exited_at_eof(deadline, || deadline).is_err());
        drop(probe);
        assert_eq!(signals.get(), 1);
    }
}
