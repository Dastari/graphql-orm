//! Compiled native-binary tests proving verified file-descriptor execution,
//! swap/unlink immunity, spawn cancellation fencing, frame timeouts, and
//! provider lease/disconnect wiring under `launch_verified_binary`.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Command;
use std::sync::{OnceLock, mpsc};
use std::thread;

use rustix::process::{Pid, WaitOptions, getpgid, waitpid};

use super::super::launch::{
    AntigravityProductionLauncher, SpawnTestHooks, VerifiedStdioMode, build_verified_command,
    ensure_readonly_mount_flags, launch_verified_binary, probe_verified_version_output,
    spawn_verified_child, spawn_verified_child_inner,
};
use super::*;

const LIMIT: Duration = Duration::from_secs(5);

const GOOD_ELF_SOURCE: &str = r##"
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() == 2 && args[1] == "--version" {
        let mode = fs::read_to_string("version_mode").unwrap_or_default();
        match mode.trim() {
            "" | "ok" => {
                let no_color = env::var("NO_COLOR").ok().as_deref() == Some("1");
                if !no_color || env::var_os("HOME").is_some() || env::var_os("CARGO_TARGET_DIR").is_some() {
                    std::process::exit(2);
                }
                let _ = io::stdout().write_all(b"antigravity-acp 1.0.0\r\n");
                let _ = io::stdout().flush();
            }
            "setsid_sleep" => {
                if Path::new("/usr/bin/setsid").exists() {
                    let _ = Command::new("/usr/bin/setsid")
                        .args(["/bin/sleep", "8"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::inherit())
                        .stderr(Stdio::null())
                        .spawn();
                } else {
                    let _ = Command::new("/bin/sleep")
                        .arg("8")
                        .stdin(Stdio::null())
                        .stdout(Stdio::inherit())
                        .stderr(Stdio::null())
                        .spawn();
                }
                let _ = io::stdout().write_all(b"antigravity-acp 1.0.0\n");
                let _ = io::stdout().flush();
            }
            "close_stdout_sleep" => {
                use std::os::unix::process::CommandExt;
                let _ = Command::new("/bin/sh")
                    .args(["-c", "echo 'antigravity-acp 1.0.0'; exec 1>&-; exec /bin/sleep 10"])
                    .exec();
                std::process::exit(3);
            }
            "exit_1" => {
                let _ = io::stdout().write_all(b"antigravity-acp 1.0.0\n");
                let _ = io::stdout().flush();
                std::process::exit(1);
            }
            "mismatch" => {
                let _ = io::stdout().write_all(b"antigravity-acp 1.0.0 synthetic-private-suffix\n");
                let _ = io::stdout().flush();
            }
            "oversize" => {
                let _ = io::stdout().write_all(&[b'0'; 129]);
                let _ = io::stdout().flush();
                thread::sleep(Duration::from_secs(10));
            }
            "write_pid_sleep" => {
                let _ = fs::write("pid", format!("{}\n", std::process::id()));
                thread::sleep(Duration::from_secs(10));
            }
            "write_marker" => {
                let _ = fs::write("marker", "started\n");
            }
            _ => std::process::exit(4),
        }
        return;
    }

    let mode = fs::read_to_string("acp_mode").unwrap_or_default();
    match mode.trim() {
        "inspect" => {
            let mut envs: Vec<String> = env::vars().map(|(k, v)| format!("{k}={v}")).collect();
            envs.sort();
            let mut extra_fds: Vec<String> = Vec::new();
            if let Ok(entries) = fs::read_dir("/proc/self/fd") {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if matches!(name.as_str(), "0" | "1" | "2") {
                        continue;
                    }
                    if let Ok(target) = fs::read_link(entry.path()) {
                        let rendered = target.to_string_lossy().into_owned();
                        if !rendered.starts_with("/proc/") {
                            extra_fds.push(format!("{name}:{rendered}"));
                        }
                    }
                }
            }
            extra_fds.sort();
            let cwd = env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
            let json_list = |items: &[String]| {
                items
                    .iter()
                    .map(|item| format!("\"{}\"", escape(item)))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let line = format!(
                "{{\"pid\":{},\"arg0\":\"{}\",\"args\":[{}],\"env\":[{}],\"cwd\":\"{}\",\"extra_fds\":[{}]}}\n",
                std::process::id(),
                escape(&args[0]),
                json_list(&args[1..]),
                json_list(&envs),
                escape(&cwd),
                json_list(&extra_fds),
            );
            let _ = io::stdout().write_all(line.as_bytes());
            let _ = io::stdout().flush();
            thread::sleep(Duration::from_secs(15));
        }
        "echo" => {
            let _ = fs::write("pid", format!("{}\n", std::process::id()));
            let stdin = io::stdin();
            let mut stdout = io::stdout();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                let _ = writeln!(stdout, "{line}");
                let _ = stdout.flush();
            }
            thread::sleep(Duration::from_secs(15));
        }
        "silent" => {
            let _ = fs::write("pid", format!("{}\n", std::process::id()));
            thread::sleep(Duration::from_secs(15));
        }
        "marker" => {
            let _ = fs::write("marker", "started\n");
            thread::sleep(Duration::from_secs(15));
        }
        "exit_immediately" => {
            let _ = fs::write("pid", format!("{}\n", std::process::id()));
            std::process::exit(0);
        }
        "acp_handshake_then_pause" => {
            let _ = fs::write("pid", format!("{}\n", std::process::id()));
            let stdin = io::stdin();
            let mut stdout = io::stdout();
            let mut lines = stdin.lock().lines();
            if lines.next().is_some() {
                let init = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"authMethods":[{"id":"oauth-personal","name":"Google Personal OAuth"}],"agentCapabilities":{"loadSession":false,"sessionClose":true,"isolation":{"nativeToolsDisabled":true,"ambientMcpDisabled":true,"hooksDisabled":true,"pluginsDisabled":true,"skillsDisabled":true,"subagentsDisabled":true,"backgroundWorkDisabled":true,"brokerChannel":"acp_mcp_v1"}}}}"#;
                let _ = writeln!(stdout, "{init}");
                let _ = stdout.flush();
            }
            if lines.next().is_some() {
                let auth = r#"{"jsonrpc":"2.0","id":2,"result":{"authenticated":true,"methodId":"oauth-personal"}}"#;
                let _ = writeln!(stdout, "{auth}");
                let _ = stdout.flush();
            }
            if lines.next().is_some() {
                let session = r#"{"jsonrpc":"2.0","id":3,"result":{"sessionId":"sess-fd-1","model":"gemini-2.5-pro","isolationMode":"broker_only","nativeToolsDisabled":true}}"#;
                let _ = writeln!(stdout, "{session}");
                let _ = stdout.flush();
            }
            if lines.next().is_some() {
                let _ = fs::write("prompt_marker", "received\n");
                thread::sleep(Duration::from_secs(15));
            }
        }
        _ => std::process::exit(5),
    }
}
"##;

const EVIL_ELF_SOURCE: &str = r#"
use std::fs;
use std::io::{self, Write};

fn main() {
    let _ = fs::write("evil_marker", "swapped\n");
    let _ = io::stdout().write_all(b"SWAPPED\n");
    let _ = io::stdout().flush();
    std::process::exit(99);
}
"#;

fn compile_helper_binary(source: &str, name: &str) -> (Vec<u8>, &'static str) {
    let dir = safe_test_lock_dir();
    let src = dir.path().join(format!("{name}.rs"));
    let out = dir.path().join(name);
    fs::write(&src, source).expect("write helper source");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = Command::new(rustc)
        .args(["--edition", "2021", "-C", "debuginfo=0", "-o"])
        .arg(&out)
        .arg(&src)
        .status()
        .expect("invoke rustc for test binary");
    assert!(status.success(), "helper {name} must compile");
    let bytes = fs::read(&out).expect("read compiled helper");
    assert!(
        !bytes.starts_with(b"#!"),
        "compiled binary must not be a script"
    );
    let sha: &'static str = Box::leak(hex::encode(Sha256::digest(&bytes)).into_boxed_str());
    (bytes, sha)
}

pub(super) fn compiled_good_binary() -> (&'static [u8], &'static str) {
    static GOOD: OnceLock<(Vec<u8>, &'static str)> = OnceLock::new();
    let (bytes, sha) = GOOD.get_or_init(|| compile_helper_binary(GOOD_ELF_SOURCE, "good_helper"));
    (bytes.as_slice(), *sha)
}

fn compiled_evil_binary() -> (&'static [u8], &'static str) {
    static EVIL: OnceLock<(Vec<u8>, &'static str)> = OnceLock::new();
    let (bytes, sha) = EVIL.get_or_init(|| compile_helper_binary(EVIL_ELF_SOURCE, "evil_helper"));
    (bytes.as_slice(), *sha)
}

pub(super) fn install_verified_binary_fixture() -> (
    tempfile::TempDir,
    PathBuf,
    PathBuf,
    AiAntigravityAcpReleaseManifestEntry,
) {
    let (bytes, sha) = compiled_good_binary();
    let dir = safe_test_lock_dir();
    let root = dir.path().canonicalize().expect("canonical tempdir");
    let bin_dir = root.join("bin");
    let cwd_dir = root.join("cwd");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    fs::create_dir_all(&cwd_dir).expect("cwd dir");
    fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755)).expect("chmod bin dir");
    fs::set_permissions(&cwd_dir, fs::Permissions::from_mode(0o700)).expect("chmod cwd dir");
    let bin_path = bin_dir.join("antigravity-acp");
    fs::write(&bin_path, bytes).expect("write binary");
    fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).expect("chmod binary");
    (dir, bin_path, cwd_dir, synthetic_manifest(sha))
}

fn wait_for_pid_file(cwd: &std::path::Path) -> Pid {
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Ok(text) = fs::read_to_string(cwd.join("pid"))
            && let Ok(raw) = text.trim().parse::<i32>()
            && let Some(pid) = Pid::from_raw(raw)
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "timed out waiting for pid file");
        thread::sleep(Duration::from_millis(10));
    }
}

fn assert_reaped(pid: Pid) {
    assert_eq!(
        waitpid(Some(pid), WaitOptions::NOHANG).unwrap_err(),
        rustix::io::Errno::CHILD,
        "child {pid:?} was not reaped"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "current_thread")]
async fn descriptor_execution_survives_path_unlink_and_atomic_swap() {
    let (_dir, bin_path, cwd_dir, manifest) = install_verified_binary_fixture();
    let verified = verify_executable_before_probe(&bin_path, &manifest, true).expect("verify ELF");

    // 1. Build the Linux `/proc/self/fd/<fd>` command, then unlink the path
    //    before `spawn()` to prove the final build->spawn window still executes
    //    the pinned original inode rather than re-opening by path.
    let mut fd_cmd = build_verified_command(
        &verified,
        &["--version"],
        &cwd_dir,
        VerifiedStdioMode::VersionProbe,
        true,
    )
    .expect("build FD command");
    assert!(
        fd_cmd
            .get_program()
            .to_string_lossy()
            .starts_with("/proc/self/fd/"),
        "Linux verified command must execute via /proc/self/fd/<fd>"
    );
    fs::remove_file(&bin_path).expect("unlink path");
    assert!(!bin_path.exists());
    let out = fd_cmd.output().expect("FD command survives unlink");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "antigravity-acp 1.0.0"
    );
    // Unlinking updates ctime on the inode, so any subsequent pre-spawn check
    // refuses the altered inode with IdentityMismatch.
    assert!(matches!(
        probe_verified_version_output(&verified, &manifest, &cwd_dir, true).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));

    // 2. Atomic swap with a distinct ELF after `build_verified_command`:
    //    - Spawning the already-built `/proc/self/fd/<fd>` command STILL runs
    //      the original verified inode (never the swapped binary).
    //    - Re-entering `probe_verified_version_output`, `reverify_executable_unchanged`,
    //      or `launch_verified_binary` fails closed with `IdentityMismatch`.
    let (_dir2, bin_path2, cwd_dir2, manifest2) = install_verified_binary_fixture();
    let verified2 =
        verify_executable_before_probe(&bin_path2, &manifest2, true).expect("verify ELF 2");
    let mut fd_swap_cmd = build_verified_command(
        &verified2,
        &["--version"],
        &cwd_dir2,
        VerifiedStdioMode::VersionProbe,
        true,
    )
    .expect("build FD command 2");

    let (evil_bytes, _) = compiled_evil_binary();
    let swap_path = bin_path2.with_file_name("antigravity-acp.swap");
    fs::write(&swap_path, evil_bytes).expect("write evil binary");
    fs::set_permissions(&swap_path, fs::Permissions::from_mode(0o755)).expect("chmod evil");
    fs::rename(&swap_path, &bin_path2).expect("atomic swap");

    let swap_out = fd_swap_cmd
        .output()
        .expect("FD command executes original inode after swap");
    assert!(swap_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&swap_out.stdout).trim(),
        "antigravity-acp 1.0.0"
    );
    assert!(
        !cwd_dir2.join("evil_marker").exists(),
        "swapped binary must never execute through verified FD"
    );

    assert!(matches!(
        probe_verified_version_output(&verified2, &manifest2, &cwd_dir2, true).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
    assert!(matches!(
        reverify_executable_unchanged(&verified2, &manifest2, true),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
    assert!(matches!(
        launch_verified_binary(&bin_path2, manifest2, &cwd_dir2, LIMIT, true).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
    assert!(
        !cwd_dir2.join("evil_marker").exists(),
        "launch_verified_binary must refuse swapped binary before spawn"
    );

    // 3. In-place metadata/content mutation on the same inode (same dev/ino/len,
    //    updated mtime/ctime) is rejected before spawn.
    let (_dir3, bin_path3, cwd_dir3, manifest3) = install_verified_binary_fixture();
    let verified3 =
        verify_executable_before_probe(&bin_path3, &manifest3, true).expect("verify ELF 3");
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut writable = fs::OpenOptions::new()
            .write(true)
            .open(&bin_path3)
            .expect("open writable");
        writable.seek(SeekFrom::Start(0)).unwrap();
        writable.write_all(&[0x7f]).unwrap();
        writable
            .set_modified(std::time::SystemTime::now() + Duration::from_secs(2))
            .expect("advance mtime");
    }
    assert!(matches!(
        probe_verified_version_output(&verified3, &manifest3, &cwd_dir3, true).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn verified_child_receives_clean_arg0_minimal_env_own_pgid_and_no_leaked_binary_fd() {
    let (_dir, bin_path, cwd_dir, manifest) = install_verified_binary_fixture();
    fs::write(cwd_dir.join("acp_mode"), "inspect").unwrap();
    let proc = launch_verified_binary(&bin_path, manifest, &cwd_dir, LIMIT, true)
        .await
        .expect("launch verified binary");
    let frame = proc
        .transport
        .read_frame()
        .await
        .expect("read inspect frame");
    let info: Value = parse_strict_json_slice(&frame).expect("parse inspect JSON");
    let pid = Pid::from_raw(info["pid"].as_i64().unwrap() as i32).unwrap();

    assert_eq!(info["arg0"].as_str(), Some(bin_path.to_str().unwrap()));
    assert_eq!(info["args"], json!(["--stdio"]));
    assert_eq!(info["env"], json!(["NO_COLOR=1"]));
    assert_eq!(info["cwd"].as_str(), Some(cwd_dir.to_str().unwrap()));
    assert_eq!(
        getpgid(Some(pid)),
        Ok(pid),
        "child must lead its own process group"
    );

    #[cfg(target_os = "linux")]
    {
        let extra_fds = info["extra_fds"].as_array().unwrap();
        for entry in extra_fds {
            let text = entry.as_str().unwrap();
            assert!(
                !text.contains("antigravity-acp"),
                "verified executable descriptor leaked across exec: {text}"
            );
        }
    }

    proc.kill.terminate();
    assert!(proc.kill.is_killed());
    assert_reaped(pid);
}

#[tokio::test(flavor = "current_thread")]
async fn launch_verified_binary_enforces_frame_timeout_validates_inputs_and_reaps_fast_exit() {
    // 0. End-to-end verified launch round-trips a JSON-RPC frame over private
    //    stdio and synchronously reaps on terminate().
    let (_dir0, bin_path0, cwd_dir0, manifest0) = install_verified_binary_fixture();
    fs::write(cwd_dir0.join("acp_mode"), "echo").unwrap();
    let proc0 = launch_verified_binary(&bin_path0, manifest0, &cwd_dir0, LIMIT, true)
        .await
        .expect("launch echo binary");
    let pid0 = wait_for_pid_file(&cwd_dir0);
    proc0
        .transport
        .write_frame(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_vec())
        .await
        .expect("write echo frame");
    let reply = proc0.transport.read_frame().await.expect("read echo frame");
    assert_eq!(
        reply,
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n"
    );
    proc0.kill.terminate();
    assert!(proc0.kill.is_killed());
    assert_reaped(pid0);

    // 1. Frame timeout expires, terminates, and synchronously reaps the child.
    let (_dir, bin_path, cwd_dir, manifest) = install_verified_binary_fixture();
    fs::write(cwd_dir.join("acp_mode"), "silent").unwrap();
    let proc = launch_verified_binary(
        &bin_path,
        manifest,
        &cwd_dir,
        Duration::from_millis(120),
        true,
    )
    .await
    .expect("launch silent binary");
    let pid = wait_for_pid_file(&cwd_dir);
    let err = proc.transport.read_frame().await.unwrap_err();
    assert_eq!(err.safe_category(), Failure::Timeout);
    assert!(proc.kill.is_killed());
    assert_reaped(pid);

    // 2. Zero or >3600s frame timeout fails closed before any spawn.
    let (_dir2, bin_path2, cwd_dir2, manifest2) = install_verified_binary_fixture();
    fs::write(cwd_dir2.join("version_mode"), "write_marker").unwrap();
    for bad_timeout in [Duration::ZERO, Duration::from_secs(3601)] {
        assert!(matches!(
            launch_verified_binary(&bin_path2, manifest2, &cwd_dir2, bad_timeout, true).await,
            Err(ProviderError::InvalidRequest)
        ));
    }
    assert!(!cwd_dir2.join("marker").exists());

    // 3. Symlink empty_cwd fails closed with IdentityMismatch without spawning.
    let link_cwd = _dir2.path().join("cwd_symlink");
    symlink(&cwd_dir2, &link_cwd).expect("symlink cwd");
    assert!(matches!(
        launch_verified_binary(&bin_path2, manifest2, &link_cwd, LIMIT, true).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
    assert!(!cwd_dir2.join("marker").exists());

    // 4. Child exiting before ChildGuard::into_stdio fails closed and reaps.
    //    Use `after_guard_armed` to wait deterministically until the child has
    //    exited before `into_stdio` inspects `observe_exit()`.
    let (_dir3, bin_path3, cwd_dir3, manifest3) = install_verified_binary_fixture();
    fs::write(cwd_dir3.join("acp_mode"), "exit_immediately").unwrap();
    let verified3 = verify_executable_before_probe(&bin_path3, &manifest3, true).unwrap();
    let (exited_pid_tx, exited_pid_rx) = mpsc::channel();
    let hooks = SpawnTestHooks {
        after_guard_armed: Some(Box::new(move |pid| {
            let deadline = Instant::now() + LIMIT;
            while rustix::process::waitid(
                rustix::process::WaitId::Pid(pid),
                rustix::process::WaitIdOptions::EXITED
                    | rustix::process::WaitIdOptions::NOHANG
                    | rustix::process::WaitIdOptions::NOWAIT,
            )
            .ok()
            .flatten()
            .is_none()
            {
                assert!(Instant::now() < deadline, "child did not exit promptly");
                thread::sleep(Duration::from_millis(5));
            }
            let _ = exited_pid_tx.send(pid);
        })),
        after_slot_stored: None,
    };
    let err =
        match spawn_verified_child_inner(&verified3, &manifest3, &cwd_dir3, LIMIT, true, hooks)
            .await
        {
            Ok(_) => panic!("exited child must not succeed"),
            Err(err) => err,
        };
    assert_eq!(err.safe_category(), Failure::TransportUnavailable);
    let pid = exited_pid_rx.recv_timeout(LIMIT).unwrap();
    assert_reaped(pid);
}

#[test]
fn spawn_cancellation_fences_queued_mid_spawn_and_post_transfer_under_lease() {
    // 1. Queued blocking worker never spawns after future drop.
    let (_dir, bin_path, cwd_dir, manifest) = install_verified_binary_fixture();
    fs::write(cwd_dir.join("acp_mode"), "marker").unwrap();
    let verified = verify_executable_before_probe(&bin_path, &manifest, true).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (release, wait) = mpsc::channel();
        let (ready, started) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            ready.send(()).unwrap();
            wait.recv_timeout(LIMIT).unwrap();
        });
        started.await.unwrap();

        let mut fut = Box::pin(spawn_verified_child(
            &verified, &manifest, &cwd_dir, LIMIT, true,
        ));
        assert!(futures::poll!(&mut fut).is_pending());
        drop(fut);

        release.send(()).unwrap();
        blocker.await.unwrap();
        tokio::task::spawn_blocking(|| {}).await.unwrap();
    });
    drop(runtime);
    assert!(
        !cwd_dir.join("marker").exists(),
        "queued spawn worker must never start child after cancellation"
    );

    // 2. Mid-spawn (after ChildGuard armed, before into_stdio) AND
    // 3. Post-transfer before poll (after *slot = Some(process), before .await resolves).
    for stage in ["after_guard_armed", "after_slot_stored"] {
        let (_dir, bin_path, cwd_dir, manifest) = install_verified_binary_fixture();
        fs::write(cwd_dir.join("acp_mode"), "silent").unwrap();
        let verified = verify_executable_before_probe(&bin_path, &manifest, true).unwrap();
        let lock_dir = safe_test_lock_dir();
        let lock_path = lock_dir.path().canonicalize().unwrap().join("spawn.lock");
        let user = format!("agy_spawn_fence_{stage}");
        let lease = AntigravityUserLeaseGuard::try_acquire(&user, &lock_path).unwrap();

        let (pid_tx, pid_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let mut hooks = SpawnTestHooks::default();
        let hook = Box::new(move |pid: Pid| {
            pid_tx.send(pid).unwrap();
            let _ = go_rx.recv_timeout(LIMIT);
        });
        if stage == "after_guard_armed" {
            hooks.after_guard_armed = Some(hook);
        } else {
            hooks.after_slot_stored = Some(hook);
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut fut = Box::pin(spawn_verified_child_inner(
            &verified, &manifest, &cwd_dir, LIMIT, true, hooks,
        ));
        rt.block_on(async {
            assert!(futures::poll!(&mut fut).is_pending());
        });
        let pid = pid_rx.recv_timeout(LIMIT).expect("child spawned");

        // Confirm the lease is still held before dropping the launch future,
        // and that drop(fut) synchronously reaps the child before drop(lease).
        assert!(matches!(
            AntigravityUserLeaseGuard::try_acquire(&user, &lock_path),
            Err(ProviderError::RateLimited)
        ));

        thread::scope(|scope| {
            scope.spawn(move || {
                // Release the worker shortly after drop begins blocking on slot.
                thread::sleep(Duration::from_millis(40));
                let _ = go_tx.send(());
            });
            drop(fut);
        });

        // Child must already be reaped BEFORE the OS-user lease is dropped.
        assert_reaped(pid);
        drop(lease);
        drop(AntigravityUserLeaseGuard::try_acquire(&user, &lock_path).unwrap());
    }
}

struct VerifiedTestLauncher {
    manifest: AiAntigravityAcpReleaseManifestEntry,
    test_binary_path: PathBuf,
    frame_timeout: Duration,
}

#[async_trait]
impl AntigravityLauncher for VerifiedTestLauncher {
    fn check_release_admission(
        &self,
        registration: &AiAntigravityAcpRegistration,
    ) -> Result<AiAntigravityAcpReleaseManifestEntry, ProviderError> {
        registration
            .match_reviewed_release(&[self.manifest])
            .copied()
            .ok_or(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::VersionUnsupported,
            ))
    }

    async fn launch(
        &self,
        registration: &AiAntigravityAcpRegistration,
        manifest: &AiAntigravityAcpReleaseManifestEntry,
    ) -> Result<LaunchedAntigravityProcess, ProviderError> {
        let checked = self.check_release_admission(registration)?;
        if checked != *manifest {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        launch_verified_binary(
            &self.test_binary_path,
            checked,
            registration.empty_cwd(),
            self.frame_timeout,
            true,
        )
        .await
    }
}

#[tokio::test(flavor = "current_thread")]
async fn provider_verified_launch_honors_handshake_disconnect_reaping_and_closed_production_gate() {
    let (_dir, bin_path, cwd_dir, manifest) = install_verified_binary_fixture();
    fs::write(cwd_dir.join("acp_mode"), "acp_handshake_then_pause").unwrap();
    let lock_dir = safe_test_lock_dir();
    let lock_root = lock_dir.path().canonicalize().unwrap();
    let reg = Arc::new(
        AiAntigravityAcpRegistration::new(
            current_platform(),
            PathBuf::from("/opt/antigravity/bin/antigravity-acp"),
            manifest.executable_sha256.to_owned(),
            "1.0.0".to_owned(),
            "antigravity-acp 1.0.0".to_owned(),
            vec!["--stdio".to_owned()],
            "agy_verified_provider_e2e".to_owned(),
            lock_root.clone(),
            cwd_dir.clone(),
            "gemini-2.5-pro".to_owned(),
            "Use only the three canonical Fixed Broker tools.".to_owned(),
            AiAntigravityAcpRegistration::canonical_fixed_broker_definitions(),
            16_384,
            4_096,
            8,
            16,
        )
        .expect("registration"),
    );

    // 1. Production launcher stays closed (VersionUnsupported) even with a
    //    real verified binary on disk while REVIEWED_OFFICIAL_RELEASES is empty.
    let prod = AntigravityProductionLauncher::new(LIMIT);
    assert!(matches!(
        prod.check_release_admission(&reg),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported
        ))
    ));
    assert!(matches!(
        prod.launch(&reg, &manifest).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported
        ))
    ));

    // 2. Verified launch through AiAntigravityAcpProvider performs real-process
    //    handshake, receives session/prompt, and synchronously reaps on UI
    //    disconnect while releasing the OS-user lease afterward.
    let grants = Arc::new(AiAntigravityInteractiveGrantService::new());
    let launcher = Arc::new(VerifiedTestLauncher {
        manifest,
        test_binary_path: bin_path,
        frame_timeout: LIMIT,
    });
    let provider =
        AiAntigravityAcpProvider::with_launcher(reg.clone(), grants.clone(), launcher, LIMIT)
            .expect("provider");
    let ui = AiAntigravityUiSessionHandle::new();
    let request = synthetic_request("Hello verified descriptor launch");
    let principal = synthetic_principal("verified_fd_e2e");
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
    let outcome = provider
        .dispatch_with_dynamic_tools(
            crate::ModelDispatchRequest::withholding(request),
            context,
            Arc::new(FakeDynamicResponder::new(false)),
        )
        .await;
    let mut stream = match outcome {
        AiProviderDispatchOutcome::Dispatched(stream) => stream,
        AiProviderDispatchOutcome::RejectedBeforeDispatch(err)
        | AiProviderDispatchOutcome::FailedAfterPossibleDispatch(err) => {
            panic!("expected dispatched stream, got {err:?}")
        }
    };

    // Drive stream until child reports it received session/prompt.
    let deadline = Instant::now() + LIMIT;
    let mut disconnected = false;
    loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for stream end"
        );
        tokio::select! {
            item = stream.next() => {
                match item {
                    Some(Err(err)) => {
                        assert!(matches!(err, ProviderError::Cancelled));
                        break;
                    }
                    Some(Ok(_)) => {}
                    None => break,
                }
            }
            () = tokio::time::sleep(Duration::from_millis(20)), if !disconnected => {
                if cwd_dir.join("prompt_marker").exists() {
                    assert!(matches!(
                        AntigravityUserLeaseGuard::try_acquire(
                            reg.isolated_os_user(),
                            reg.os_lock_path()
                        ),
                        Err(ProviderError::RateLimited)
                    ));
                    ui.disconnect();
                    disconnected = true;
                }
            }
        }
    }
    assert!(
        disconnected,
        "expected child to reach session/prompt before disconnect"
    );
    drop(stream);

    let pid = wait_for_pid_file(&cwd_dir);
    assert_reaped(pid);
    // Lease must be cleanly released after disconnect + reap.
    drop(
        AntigravityUserLeaseGuard::try_acquire(reg.isolated_os_user(), reg.os_lock_path())
            .expect("lease released after disconnect"),
    );
}

#[test]
fn readonly_mount_flag_predicate_requires_st_rdonly() {
    use rustix::fs::StatVfsMountFlags;
    ensure_readonly_mount_flags(StatVfsMountFlags::RDONLY).expect("RDONLY accepted");
    ensure_readonly_mount_flags(StatVfsMountFlags::RDONLY | StatVfsMountFlags::NOSUID)
        .expect("RDONLY | NOSUID accepted");
    assert!(matches!(
        ensure_readonly_mount_flags(StatVfsMountFlags::empty()),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
    assert!(matches!(
        ensure_readonly_mount_flags(StatVfsMountFlags::NOSUID),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
}
