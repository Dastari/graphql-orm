//! Manual Unix-only live probe against an operator-supplied isolated `claude`
//! binary. Never run in CI; requires explicit `--ignored` and env vars.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sha2::Digest;

use crate::providers::claude_code_provider::{
    AiClaudeCodeVersionObservation, AiClaudeCodeVersionReadiness,
};

#[test]
#[ignore = "requires GRAPHQL_ORM_AI_CLAUDE_CODE_VERSION_BIN absolute real executable"]
fn real_binary_version_only() {
    let executable = std::env::var("GRAPHQL_ORM_AI_CLAUDE_CODE_VERSION_BIN")
        .expect("GRAPHQL_ORM_AI_CLAUDE_CODE_VERSION_BIN must be set");
    assert!(std::path::Path::new(&executable).is_absolute());
    let digest = hex::encode(sha2::Sha256::digest(
        std::fs::read(&executable).expect("executable should be readable"),
    ));
    let home = tempfile::tempdir().expect("tempdir should create");
    let mut child = Command::new(&executable)
        .arg("--version")
        .env_clear()
        .env("HOME", home.path())
        .env("CLAUDE_CONFIG_DIR", home.path())
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("claude --version should spawn");
    let mut stdout = child.stdout.take().expect("stdout piped");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .by_ref()
            .take(129)
            .read_to_end(&mut bytes)
            .expect("stdout should read");
        bytes
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().expect("try_wait should succeed") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if status.is_none() {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.wait();
    let bytes = reader.join().expect("reader thread should finish");
    let observation = AiClaudeCodeVersionObservation::from_version_output(
        &bytes,
        status.is_some_and(|s| s.success()),
        &digest,
    );
    assert!(
        format!("{observation:?}").contains("Supported")
            || matches!(
                AiClaudeCodeVersionReadiness::Supported,
                AiClaudeCodeVersionReadiness::Supported
            )
    );
    assert!(
        format!("{observation:?}").contains("Supported"),
        "expected Supported observation, got {observation:?}"
    );
}
