//! A scripted Claude Code that keeps synthetic transcripts on disk the way the
//! real CLI was observed to, and the private storage it works in. No
//! subprocess, network, or credential is involved.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Notify;
use uuid::Uuid;

use super::{
    AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory, AiClaudeCodeRegistration,
    AiClaudeCodeRetainedSessions, AiClaudeCodeSessionLaunch, AiClaudeCodeVersionObservation,
};
use crate::providers::claude_code_wire::tests_support::{
    FakeClaudeTransport, GOLDEN_SESSION_ID, golden_registration,
};
use crate::providers::claude_code_wire::{AiClaudeCodeWireProcess, AiClaudeCodeWireTransport};
use crate::{ModelToolDefinition, ProviderError};

pub(crate) const PROFILE: &str = "claude-retained";
const GOLDEN_CWD: &str = "/tmp/claude-service-isolated";

/// Private config and working roots, marked for one namespace.
pub(crate) struct Storage {
    _directory: tempfile::TempDir,
    pub(crate) config: PathBuf,
    pub(crate) working: PathBuf,
    pub(crate) retained: AiClaudeCodeRetainedSessions,
}

/// Creates a directory and any missing parents, private whatever the umask.
pub(crate) fn private_dir(path: &Path) {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
}

/// Appends to a file that is private whatever the umask.
pub(crate) fn private_file(path: &Path, content: &str) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(content.as_bytes()).unwrap();
}

pub(crate) fn unmarked_storage() -> Storage {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let (config, working) = (base.join("config"), base.join("work"));
    private_dir(&config);
    private_dir(&working);
    // Stand-ins for files the store must never touch.
    private_file(&config.join(".credentials.json"), "sentinel-credential");
    private_file(&config.join(".claude.json"), "sentinel-config");
    Storage {
        retained: AiClaudeCodeRetainedSessions::new(
            config.to_str().unwrap(),
            working.to_str().unwrap(),
            "e".repeat(64),
        )
        .unwrap(),
        _directory: directory,
        config,
        working,
    }
}

pub(crate) fn storage() -> Storage {
    let storage = unmarked_storage();
    storage.retained.provision().unwrap();
    storage
}

impl Storage {
    pub(crate) fn registration(&self) -> AiClaudeCodeRegistration {
        self.registration_for(PROFILE, vec![])
    }

    pub(crate) fn registration_for(
        &self,
        profile: &str,
        tools: Vec<ModelToolDefinition>,
    ) -> AiClaudeCodeRegistration {
        golden_registration(profile, tools, false).with_retained_sessions(self.retained.clone())
    }

    pub(crate) fn project(&self, id: Uuid) -> PathBuf {
        self.config
            .join("projects")
            .join(self.retained.project_directory(id))
    }

    pub(crate) fn transcript(&self, id: Uuid) -> PathBuf {
        self.project(id).join(format!("{id}.jsonl"))
    }

    pub(crate) fn work(&self, id: Uuid) -> PathBuf {
        self.working.join(id.to_string())
    }

    /// Lays a prompted session down without running a turn.
    pub(crate) fn seed(&self) -> Uuid {
        let id = Uuid::new_v4();
        private_dir(&self.work(id));
        write_transcript(&self.transcript(id), id, "synthetic prompt");
        id
    }

    pub(crate) fn assert_untouched_files(&self) {
        for (name, content) in [
            (".credentials.json", "sentinel-credential"),
            (".claude.json", "sentinel-config"),
        ] {
            assert_eq!(
                std::fs::read_to_string(self.config.join(name)).unwrap(),
                content
            );
        }
    }
}

pub(crate) fn write_transcript(path: &Path, id: Uuid, prompt: &str) {
    private_dir(path.parent().unwrap());
    let line = serde_json::json!({"type": "user", "sessionId": id, "message": prompt});
    private_file(path, &format!("{line}\n"));
}

#[derive(Clone, Default)]
pub(crate) struct Behaviour {
    pub(crate) reported_session: Option<String>,
    pub(crate) reported_cwd: Option<String>,
    pub(crate) unpinned: bool,
    pub(crate) fail_launch: bool,
    /// Accepts the prompt and then never answers.
    pub(crate) stall_turn: bool,
    /// Never finishes writing a prompt.
    pub(crate) stall_write: bool,
    /// Tool calls of a session's first turn; a resumed turn makes none.
    pub(crate) calls: Vec<(String, Value)>,
}

/// The run-scoped fake with the launch's own session and directory, writing a
/// transcript when prompted.
pub(crate) struct RetainedTransport {
    pub(crate) inner: FakeClaudeTransport,
    pub(crate) launch: AiClaudeCodeSessionLaunch,
    pub(crate) transcript: PathBuf,
    pub(crate) behaviour: Behaviour,
    pub(crate) prompted: AtomicBool,
    pub(crate) prompt_seen: Arc<Notify>,
    pub(crate) written: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl AiClaudeCodeWireTransport for RetainedTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        let value: Value = serde_json::from_slice(&frame).unwrap();
        if value["type"] == "user" {
            if self.behaviour.stall_write {
                self.prompt_seen.notify_one();
                std::future::pending::<()>().await;
            }
            write_transcript(
                &self.transcript,
                self.launch.session_id().parse().unwrap(),
                &value["message"].to_string(),
            );
            self.prompted.store(true, Ordering::SeqCst);
            self.prompt_seen.notify_one();
        }
        self.written.lock().unwrap().push(value);
        self.inner.write_frame(frame).await
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        if self.behaviour.stall_turn && self.prompted.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let session = self
            .behaviour
            .reported_session
            .as_deref()
            .unwrap_or(self.launch.session_id());
        let cwd = self
            .behaviour
            .reported_cwd
            .as_deref()
            .unwrap_or(self.launch.working_directory());
        loop {
            let frame = String::from_utf8(self.inner.read_frame().await?).unwrap();
            // Claude Code sends no `ui_invalidate` before a resumed prompt.
            if self.launch.resumes() && frame.contains("ui_invalidate") {
                continue;
            }
            return Ok(frame
                .replace(GOLDEN_SESSION_ID, session)
                .replace(GOLDEN_CWD, cwd)
                .into_bytes());
        }
    }
}

pub(crate) struct Factory {
    pub(crate) admits_retained: bool,
    pub(crate) behaviour: Mutex<Behaviour>,
    pub(crate) launches: Mutex<Vec<AiClaudeCodeSessionLaunch>>,
    pub(crate) run_scoped_launches: AtomicUsize,
    killed: Arc<AtomicUsize>,
    pub(crate) prompt_seen: Arc<Notify>,
    pub(crate) written: Arc<Mutex<Vec<Value>>>,
}

impl Factory {
    pub(crate) fn new(behaviour: Behaviour) -> Arc<Self> {
        Arc::new(Self {
            admits_retained: true,
            behaviour: Mutex::new(behaviour),
            launches: Mutex::default(),
            run_scoped_launches: AtomicUsize::new(0),
            killed: Arc::default(),
            prompt_seen: Arc::default(),
            written: Arc::default(),
        })
    }

    pub(crate) fn behave(&self, behaviour: Behaviour) {
        *self.behaviour.lock().unwrap() = behaviour;
    }

    pub(crate) fn launch_count(&self) -> usize {
        self.launches.lock().unwrap().len()
    }

    pub(crate) fn killed(&self) -> usize {
        self.killed.load(Ordering::SeqCst)
    }

    fn launched(&self, process: AiClaudeCodeWireProcess) -> AiClaudeCodeLaunchedProcess {
        let killed = self.killed.clone();
        AiClaudeCodeLaunchedProcess::new(Arc::new(process), move || {
            killed.fetch_add(1, Ordering::SeqCst);
        })
    }
}

#[async_trait]
impl AiClaudeCodeProcessFactory for Factory {
    fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
        true
    }

    fn admits_retained_sessions(&self, _: &AiClaudeCodeRegistration) -> bool {
        self.admits_retained
    }

    fn version_observation(
        &self,
        registration: &AiClaudeCodeRegistration,
    ) -> AiClaudeCodeVersionObservation {
        AiClaudeCodeVersionObservation::from_version_output(
            format!("{} (Claude Code)\n", registration.executable_version()).as_bytes(),
            true,
            registration.executable_sha256(),
        )
    }

    async fn launch(
        &self,
        registration: Arc<AiClaudeCodeRegistration>,
    ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
        self.run_scoped_launches.fetch_add(1, Ordering::SeqCst);
        let transport = FakeClaudeTransport::new(registration.clone(), false, false, 1);
        AiClaudeCodeWireProcess::new(registration, Arc::new(transport))
            .map(|process| self.launched(process))
    }

    async fn launch_retained(
        &self,
        registration: Arc<AiClaudeCodeRegistration>,
        launch: AiClaudeCodeSessionLaunch,
    ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
        self.launches.lock().unwrap().push(launch.clone());
        let behaviour = self.behaviour.lock().unwrap().clone();
        if behaviour.fail_launch {
            return Err(ProviderError::Unavailable);
        }
        if behaviour.unpinned {
            let plain = Arc::new(golden_registration(PROFILE, vec![], false));
            let transport = FakeClaudeTransport::new(plain.clone(), false, false, 1);
            return AiClaudeCodeWireProcess::new(plain, Arc::new(transport))
                .map(|process| self.launched(process));
        }
        let retained = registration.retained_sessions().unwrap();
        let id: Uuid = launch.session_id().parse().unwrap();
        let transport = RetainedTransport {
            inner: FakeClaudeTransport::with_calls(
                registration.clone(),
                if launch.resumes() {
                    Vec::new()
                } else {
                    behaviour.calls.clone()
                },
            ),
            transcript: Path::new(retained.config_root())
                .join("projects")
                .join(retained.project_directory(id))
                .join(format!("{id}.jsonl")),
            launch: launch.clone(),
            behaviour,
            prompted: AtomicBool::new(false),
            prompt_seen: self.prompt_seen.clone(),
            written: self.written.clone(),
        };
        AiClaudeCodeWireProcess::new_retained(registration, &launch, Arc::new(transport))
            .map(|process| self.launched(process))
    }
}
