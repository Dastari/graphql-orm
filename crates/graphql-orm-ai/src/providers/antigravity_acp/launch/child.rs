//! Exclusive ownership of an already started process group.

use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustix::process::{Pid, WaitId, WaitIdOptions, getpgid, waitid};

use super::{
    AntigravityKillHandle, Failure, LaunchedAntigravityProcess, ProviderError, kill_process_group,
};
use crate::providers::acp::classified;

// A host must leave reaping of this child to the launcher. WNOWAIT keeps
// the leader PID reserved until group teardown, but cannot exclude a host
// that concurrently waits on arbitrary children.
pub(super) trait GroupChild: Sized {
    fn observe_exit(&self) -> rustix::io::Result<Option<bool>>;
    fn terminate_and_reap(&mut self) -> std::io::Result<()>;

    // Consume even on error. Never retry a possibly recycled numeric ID.
    fn cleanup(mut self) -> std::io::Result<()> {
        self.observe_exit()?;
        self.terminate_and_reap()
    }
}

impl GroupChild for Child {
    fn observe_exit(&self) -> rustix::io::Result<Option<bool>> {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        let pid = Pid::from_child(self);
        rustix::io::retry_on_intr(|| waitid(WaitId::Pid(pid), options))
            .map(|status| status.map(|s| s.exit_status() == Some(0)))
    }

    fn terminate_and_reap(&mut self) -> std::io::Result<()> {
        // Never target a PGID obtained from the environment or getpgid().
        // A fresh child pins its own numeric ID, even after exit. A child
        // accidentally spawned in an inherited group cannot target that group.
        kill_process_group(Pid::from_child(self));
        let _ = self.kill();
        self.wait().map(|_| ())
    }
}

/// Arm immediately on successful spawn under the user lease, before any
/// fallible work or suspension. Requires a fresh, exclusively reaped child
/// started with process_group(0). Never accept a PID or a borrowed child.
pub(in crate::providers::antigravity_acp) struct ChildGuard {
    child: Option<Child>,
    #[cfg(test)]
    pub(in crate::providers::antigravity_acp) before_cleanup: Option<Box<dyn Fn(Pid) + Send>>,
}

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "pending verified descriptor launch")
)]
impl ChildGuard {
    pub(in crate::providers::antigravity_acp) fn new(child: Child) -> Self {
        Self {
            child: Some(child),
            #[cfg(test)]
            before_cleanup: None,
        }
    }

    /// The transport alone owns this guard after the synchronous handoff.
    pub(in crate::providers::antigravity_acp) fn into_stdio(
        mut self,
        frame_timeout: Duration,
    ) -> Result<LaunchedAntigravityProcess, ProviderError> {
        let unavailable = || classified(Failure::TransportUnavailable);
        let child = self.child.as_mut().ok_or_else(unavailable)?;
        match child.observe_exit() {
            Ok(None) => {}
            Ok(Some(_)) => return Err(unavailable()),
            Err(_) => {
                self.child = None;
                return Err(unavailable());
            }
        }
        let pid = Pid::from_child(child);
        if getpgid(Some(pid)) != Ok(pid) {
            return Err(unavailable());
        }
        LaunchedAntigravityProcess::from_stdio(
            child.stdin.take().ok_or_else(unavailable)?,
            child.stdout.take().ok_or_else(unavailable)?,
            child.stderr.take().ok_or_else(unavailable)?,
            Arc::new(Mutex::new(self)),
            frame_timeout,
        )
    }

    fn stop(&mut self) {
        #[cfg(test)]
        if let (Some(hook), Some(child)) = (&self.before_cleanup, &self.child) {
            hook(Pid::from_child(child));
        }
        if let Some(child) = self.child.take() {
            let _ = child.cleanup();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

// Hold the lock through wait(), so even a concurrent observer cannot report
// completion (and release the lease) while the leader is still being reaped.
impl AntigravityKillHandle for Mutex<ChildGuard> {
    fn terminate(&self) {
        self.lock().unwrap_or_else(|e| e.into_inner()).stop();
    }

    fn is_killed(&self) -> bool {
        self.lock()
            .unwrap_or_else(|e| e.into_inner())
            .child
            .is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::process::{WaitOptions, waitpid};
    use std::io::{ErrorKind, Read};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Instant;

    fn sleeper() -> Command {
        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("10")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        cmd
    }

    fn reaped(pid: Pid) {
        assert_eq!(
            waitpid(Some(pid), WaitOptions::NOHANG).unwrap_err(),
            rustix::io::Errno::CHILD
        );
    }

    #[test]
    fn incomplete_pipes_and_invalid_timeout_reap_without_runtime() {
        for missing in ["stdin", "stdout", "stderr", "timeout"] {
            let mut command = sleeper();
            let command = match missing {
                "stdin" => command.stdin(Stdio::null()),
                "stdout" => command.stdout(Stdio::null()),
                "stderr" => command.stderr(Stdio::null()),
                _ => &mut command,
            };
            let child = ChildGuard::new(command.spawn().unwrap());
            let pid = Pid::from_child(child.child.as_ref().unwrap());
            let duration = if missing == "timeout" {
                Duration::ZERO
            } else {
                Duration::from_secs(1)
            };
            let Err(error) = child.into_stdio(duration) else {
                panic!("accepted invalid {missing}");
            };
            assert_eq!(error.safe_category(), Failure::TransportUnavailable);
            reaped(pid);
        }
    }

    #[test]
    fn nonleader_refused_without_signalling_other_group_members() {
        let leader = ChildGuard::new(sleeper().spawn().unwrap());
        let group = Pid::from_child(leader.child.as_ref().unwrap());
        let member = ChildGuard::new(sleeper().process_group(group.as_raw_pid()).spawn().unwrap());
        let pid = Pid::from_child(member.child.as_ref().unwrap());
        assert!(member.into_stdio(Duration::from_secs(1)).is_err());
        reaped(pid);
        assert_eq!(leader.child.as_ref().unwrap().observe_exit(), Ok(None));
        drop(leader);
        reaped(group);
    }

    #[test]
    fn concurrent_shutdown_and_transport_drop_reap_once() {
        let mut child = ChildGuard::new(sleeper().spawn().unwrap());
        let pid = Pid::from_child(child.child.as_ref().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        child.before_cleanup = Some(Box::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        let process = child.into_stdio(Duration::from_secs(1)).unwrap();
        thread::scope(|scope| {
            for _ in 0..4 {
                let handle = process.kill.clone();
                scope.spawn(move || {
                    handle.terminate();
                    assert!(handle.is_killed());
                    reaped(pid);
                });
            }
            drop(process);
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn exited_leader_still_anchors_group_until_guard_drop() {
        let mut owner = ChildGuard::new(
            Command::new("/bin/sh")
                .args(["-c", "(printf x; exec /bin/sleep 10) & exit 0"])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .unwrap(),
        );
        let child = owner.child.as_mut().unwrap();
        let pid = Pid::from_child(child);
        let mut output = child.stdout.take().unwrap();
        rustix::io::ioctl_fionbio(&output, true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut marker = [0];
        while child.observe_exit().unwrap().is_none() || marker[0] != b'x' {
            assert!(Instant::now() < deadline);
            if marker[0] == 0 {
                match output.read(&mut marker) {
                    Ok(1) => assert_eq!(marker, [b'x']),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    other => panic!("missing marker: {other:?}"),
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        drop(owner);
        reaped(pid);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match output.read(&mut marker) {
                Ok(0) => break,
                Err(e) if e.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(5));
                }
                other => panic!("descendant kept stdout open: {other:?}"),
            }
        }
    }
}
