//! Exercise the actual provider lease and installation path with a silent child.

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

use rustix::process::{Pid, WaitOptions, waitpid};

use super::super::launch::child::ChildGuard;
use super::*;

const LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug)]
enum Scenario {
    DropBeforeTransfer,
    InterruptBeforeTransfer,
    DisconnectAfterTransfer,
    StartupTimeout,
    FailedSetup,
    DisconnectAtReturn,
    DisconnectInstalled,
}

struct Launcher {
    scenario: Scenario,
    ui: Arc<AiAntigravityUiSessionHandle>,
    cleanup: mpsc::Sender<(Pid, mpsc::Sender<()>)>,
}

#[async_trait]
impl AntigravityLauncher for Launcher {
    fn check_release_admission(
        &self,
        registration: &AiAntigravityAcpRegistration,
    ) -> Result<AiAntigravityAcpReleaseManifestEntry, ProviderError> {
        registration
            .match_reviewed_release(&[synthetic_manifest(SYNTHETIC_SHA)])
            .copied()
            .ok_or(ProviderError::Rejected)
    }

    async fn launch(
        &self,
        _: &AiAntigravityAcpRegistration,
        _: &AiAntigravityAcpReleaseManifestEntry,
    ) -> Result<LaunchedAntigravityProcess, ProviderError> {
        let mut guard = ChildGuard::new(
            Command::new("/bin/sleep")
                .arg("15")
                .env_clear()
                .process_group(0)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let cleanup = self.cleanup.clone();
        guard.before_cleanup = Some(Box::new(move |pid| {
            let (release, resume) = mpsc::channel();
            if cleanup.send((pid, release)).is_ok() {
                // A failed observer must never strand a child in Drop.
                let _ = resume.recv_timeout(LIMIT);
            }
        }));
        match self.scenario {
            Scenario::DropBeforeTransfer | Scenario::InterruptBeforeTransfer => {
                std::future::pending::<()>().await;
            }
            Scenario::FailedSetup => return guard.into_stdio(Duration::ZERO),
            _ => {}
        }
        let process = guard.into_stdio(LIMIT)?;
        match self.scenario {
            Scenario::DisconnectAfterTransfer | Scenario::StartupTimeout => {
                std::future::pending::<()>().await;
            }
            Scenario::DisconnectAtReturn => self.ui.disconnect(),
            _ => {}
        }
        Ok(process)
    }
}

/// A child that another thread forks holds a copy of the lock file until it
/// reaches `exec`. The copy must not outlast the lease, nor end it early.
#[test]
fn an_inherited_lock_file_does_not_keep_an_ended_lease() {
    let dir = safe_test_lock_dir();
    let lock = dir.path().canonicalize().unwrap().join("inherited.lock");
    let acquire = || AntigravityUserLeaseGuard::try_acquire("agy_inherited_lock", &lock);

    let lease = acquire().unwrap();
    let inherited = lease.inherited_lock_file_for_test();
    assert!(matches!(
        acquire_os_user_file_lock(&lock),
        Err(ProviderError::RateLimited)
    ));
    drop(lease);
    let next = acquire().expect("the ended lease is still held");

    // The old copy closing must not end the next lease.
    drop(inherited);
    assert!(matches!(
        acquire_os_user_file_lock(&lock),
        Err(ProviderError::RateLimited)
    ));
    drop(next);
}

#[test]
fn launch_and_install_keep_both_lease_locks_until_synchronous_cleanup() {
    use Scenario::*;

    let dir = safe_test_lock_dir();
    let reg = Arc::new(synthetic_registration_in(
        "agy_child_transfer",
        &dir.path().canonicalize().unwrap(),
    ));
    let acquire =
        || AntigravityUserLeaseGuard::try_acquire(reg.isolated_os_user(), reg.os_lock_path());
    for scenario in [
        DropBeforeTransfer,
        InterruptBeforeTransfer,
        DisconnectAfterTransfer,
        StartupTimeout,
        FailedSetup,
        DisconnectAtReturn,
        DisconnectInstalled,
    ] {
        let ui = Arc::new(AiAntigravityUiSessionHandle::new());
        let (cleanup, started) = mpsc::channel();
        let launcher = Arc::new(Launcher {
            scenario,
            ui: ui.clone(),
            cleanup,
        });
        let grants = Arc::new(AiAntigravityInteractiveGrantService::new());
        let mut provider =
            AiAntigravityAcpProvider::with_launcher(reg.clone(), grants.clone(), launcher, LIMIT)
                .unwrap();
        if matches!(scenario, StartupTimeout) {
            provider.set_startup_timeout_for_test(Duration::from_millis(100));
        }
        let request = synthetic_request("Never disclose this prompt");
        let principal = synthetic_principal("transfer");
        let binding = synthetic_binding_for(&principal);
        grants
            .issue_grant(synthetic_grant(
                &principal,
                synthetic_scope(),
                binding,
                provider.adapter_id(),
                reg.canonical_input_digest(&request).unwrap(),
                &ui,
                LIMIT,
            ))
            .unwrap();
        let context = synthetic_context(&request, binding);
        let mut dispatch = provider.dispatch_with_dynamic_tools(
            crate::ModelDispatchRequest::withholding(request),
            context,
            Arc::new(FakeDynamicResponder::new()),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        thread::scope(|scope| {
            let reg = &reg;
            let observer = scope.spawn(move || {
                let (pid, release) = started.recv_timeout(LIMIT).unwrap();
                // A free file isolates the process-local user registry from
                // the original file lock. Either can reject the same path.
                let other = reg.os_lock_path().with_file_name("independent.lock");
                drop(acquire_os_user_file_lock(&other).unwrap());
                assert!(
                    matches!(
                        AntigravityUserLeaseGuard::try_acquire(reg.isolated_os_user(), &other),
                        Err(ProviderError::RateLimited)
                    ),
                    "user registry released during {scenario:?}"
                );
                assert!(
                    matches!(
                        acquire_os_user_file_lock(reg.os_lock_path()),
                        Err(ProviderError::RateLimited)
                    ),
                    "file lock released during {scenario:?}"
                );
                assert!(
                    rustix::process::waitid(
                        rustix::process::WaitId::Pid(pid),
                        rustix::process::WaitIdOptions::NOHANG
                            | rustix::process::WaitIdOptions::EXITED
                            | rustix::process::WaitIdOptions::NOWAIT
                    )
                    .unwrap()
                    .is_none()
                );
                release.send(()).unwrap();
                pid
            });
            runtime.block_on(async {
                if !matches!(scenario, FailedSetup | DisconnectAtReturn | StartupTimeout) {
                    assert!(futures::poll!(&mut dispatch).is_pending());
                    assert!(matches!(acquire(), Err(ProviderError::RateLimited)));
                    match scenario {
                        DropBeforeTransfer => return,
                        InterruptBeforeTransfer => assert_eq!(
                            provider.interrupt_run(&binding).await.unwrap(),
                            AiProviderRunInterruptOutcome::Requested
                        ),
                        DisconnectAfterTransfer | DisconnectInstalled => ui.disconnect(),
                        _ => unreachable!(),
                    }
                }
                let outcome = tokio::time::timeout(LIMIT, &mut dispatch).await.unwrap();
                let AiProviderDispatchOutcome::RejectedBeforeDispatch(error) = outcome else {
                    panic!("unexpected dispatch: {scenario:?}");
                };
                match scenario {
                    StartupTimeout => assert_eq!(error.safe_category(), Failure::Timeout),
                    FailedSetup => assert_eq!(error.safe_category(), Failure::TransportUnavailable),
                    _ => assert!(
                        matches!(error, ProviderError::Cancelled),
                        "{scenario:?} {error:?}"
                    ),
                }
            });
            drop(runtime);
            drop(dispatch);
            let pid = observer.join().unwrap();
            assert_eq!(
                waitpid(Some(pid), WaitOptions::NOHANG).unwrap_err(),
                rustix::io::Errno::CHILD
            );
            drop(acquire().unwrap());
        });
    }
}
