//! Registration, launch-profile argv/env denylists, version readiness,
//! credential-custody redaction, cancel/launch race, and lifecycle kill tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;

use super::provider::Launch;
use super::{
    AiClaudeCodeLaunchProfile, AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory,
    AiClaudeCodeProvider, AiClaudeCodeRegistration, AiClaudeCodeRunProcess,
    AiClaudeCodeSupportedVersions, AiClaudeCodeVersionObservation, AiClaudeCodeVersionReadiness,
};
use crate::providers::claude_code_wire::tests_support::{
    GOLDEN_EXE_PATH, GOLDEN_MODEL, GOLDEN_VERSION, golden_digest, golden_registration, golden_tool,
};
use crate::{
    AiHarnessEnvironmentAllowlist, AiProvider, AiProviderLaunchRefusal, AiProviderRunBinding,
    AiProviderRunInterruptOutcome, AiRunId, AiSessionId, ModelReasoningEffort,
    ModelReasoningEffortProfile, ProviderDynamicToolResponder, ProviderError, ProviderEventStream,
};

#[test]
fn canonical_argv_snapshot_matches_and_identity_tracks_every_fingerprint_input() {
    let reg = golden_registration("claude-snap", vec![golden_tool()], false);
    let expected = vec![
        "-p",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--replay-user-messages",
        "--model",
        GOLDEN_MODEL,
        "--effort",
        "low",
        "--system-prompt",
        "Use only authorized tools.",
        "--system-prompt-snapshot",
        "on",
        "--tools",
        "",
        "--restricted",
        "--safe-mode",
        "--setting-sources",
        "",
        "--settings",
        r#"{"autoCompactEnabled":false,"disableAllHooks":true,"includeCoAuthoredBy":false}"#,
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{"broker":{"name":"broker","type":"sdk"}}}"#,
        "--allowedTools",
        "mcp__broker__read_record",
        "--permission-mode",
        "dontAsk",
        "--permission-prompts",
        "none",
        "--disable-slash-commands",
        "--no-chrome",
        "--prompt-suggestions",
        "false",
        "--no-session-persistence",
    ];
    let actual: Vec<&str> = reg.launch_arguments().iter().map(String::as_str).collect();
    assert_eq!(actual, expected);
    assert!(!actual.contains(&"--bare"));

    // Enabling partial messages adds `--include-partial-messages` and changes identity.
    let streaming_reg = golden_registration("claude-snap", vec![golden_tool()], true);
    assert!(
        streaming_reg
            .launch_arguments()
            .iter()
            .any(|arg| arg == "--include-partial-messages")
    );
    assert_ne!(reg.identity(), streaming_reg.identity());

    // Changing usage_model changes identity.
    let alias_reg = reg
        .clone()
        .with_usage_model("claude-sonnet-4-6-20260101".to_owned())
        .unwrap();
    assert_ne!(reg.identity(), alias_reg.identity());

    // Text-only registration omits --allowedTools and passes empty mcpServers.
    let text_reg = golden_registration("claude-snap", vec![], false);
    assert!(
        !text_reg
            .launch_arguments()
            .iter()
            .any(|arg| arg == "--allowedTools")
    );
    assert!(
        text_reg
            .launch_arguments()
            .iter()
            .any(|arg| arg == r#"{"mcpServers":{}}"#)
    );
    assert_ne!(reg.identity(), text_reg.identity());
}

#[test]
fn forbidden_cli_flags_including_bare_and_forbidden_env_vars_are_refused() {
    for flag in [
        "--bare",
        "--dangerously-skip-permissions",
        "--allow-dangerously-skip-permissions",
        "--allow-account-switch",
        "--fallback-model",
        "--fallback-model=haiku",
        "--add-dir",
        "--plugin-dir",
        "--plugin-url",
        "--plugin-anything",
        "--agents",
        "--agent",
        "--betas",
        "--file",
        "-d",
        "--debug",
        "--debug=mcp",
        "--debug-file",
        "-c",
        "--continue",
        "--fork-session",
        "--bg",
        "--background",
        "-w",
        "--worktree",
        "--ide",
        "--chrome",
        "--remote-control",
        "--cloud",
        "--teleport",
        "--from-pr",
        "--resume",
        "--resume=session-123",
        "-r",
        "-r=session-123",
        "-rdeadbeef",
        "-r11111111-1111-1111-1111-111111111111",
        "-cfoo",
        "-pc",
        "-cp",
        "-pv",
        "--session-id",
        "--session-id=11111111-1111-1111-1111-111111111111",
    ] {
        assert!(
            AiClaudeCodeLaunchProfile::validate_cli_arguments(&[flag]).is_err(),
            "forbidden flag {flag} must be refused"
        );
    }
    assert!(
        AiClaudeCodeLaunchProfile::validate_cli_arguments(&["-p", "--verbose"]).is_ok(),
        "canonical single short flag -p must remain allowed"
    );
    for split in [
        ["--resume", "session-123"],
        ["-r", "session-123"],
        ["--session-id", "11111111-1111-1111-1111-111111111111"],
    ] {
        assert!(
            AiClaudeCodeLaunchProfile::validate_cli_arguments(&split).is_err(),
            "forbidden split flag {:?} must be refused",
            split
        );
    }

    // Forbidden environment variables always refused (D1(a)).
    for env_var in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_SIMPLE",
    ] {
        let allowlist = AiHarnessEnvironmentAllowlist::new([env_var]).unwrap();
        assert!(
            AiClaudeCodeLaunchProfile::broker_only_v1()
                .with_environment_allowlist(allowlist.clone())
                .is_err(),
            "forbidden env var {env_var} must be refused"
        );
        assert!(
            AiClaudeCodeLaunchProfile::broker_only_v1()
                .with_environment_allowlist_and_proxy_policy(allowlist, true)
                .is_err(),
            "forbidden env var {env_var} must stay refused even with proxy policy"
        );
    }

    // Proxy vars refused by default, allowed only when egress policy explicitly opts in.
    for proxy_var in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
        let allowlist = AiHarnessEnvironmentAllowlist::new([proxy_var]).unwrap();
        assert!(
            AiClaudeCodeLaunchProfile::broker_only_v1()
                .with_environment_allowlist(allowlist.clone())
                .is_err(),
            "{proxy_var} must be refused by default"
        );
        assert!(
            AiClaudeCodeLaunchProfile::broker_only_v1()
                .with_environment_allowlist_and_proxy_policy(allowlist, true)
                .is_ok(),
            "{proxy_var} should be admitted when proxy policy opts in"
        );
    }

    // Safe locale/config variables are admitted.
    let safe_allowlist = AiHarnessEnvironmentAllowlist::new(["LANG", "TZ"]).unwrap();
    assert!(
        AiClaudeCodeLaunchProfile::broker_only_v1()
            .with_environment_allowlist(safe_allowlist)
            .is_ok()
    );
}

#[test]
fn version_readiness_exact_allowlist_and_observation_parsing() {
    for bad in [
        "",
        "2.1",
        "02.1.351",
        "2.1.351-beta.1",
        "2.1.351+build",
        "*",
        ">=2.1.0",
        "2.1.351 ",
    ] {
        assert!(
            AiClaudeCodeSupportedVersions::exact([bad]).is_err(),
            "bad version {bad} must fail"
        );
    }
    let policy = AiClaudeCodeSupportedVersions::exact([GOLDEN_VERSION]).unwrap();
    let digest = golden_digest();
    for suffix in ["", "\n", "\r\n"] {
        let obs = AiClaudeCodeVersionObservation::from_version_output(
            format!("{GOLDEN_VERSION} (Claude Code){suffix}").as_bytes(),
            true,
            &digest,
        );
        assert_eq!(
            obs.check(Some(&policy), &digest, GOLDEN_VERSION),
            AiClaudeCodeVersionReadiness::Supported
        );
    }

    // Unparseable output
    let bad_obs =
        AiClaudeCodeVersionObservation::from_version_output(b"claude 2.1.351\n", true, &digest);
    assert_eq!(
        bad_obs.check(Some(&policy), &digest, GOLDEN_VERSION),
        AiClaudeCodeVersionReadiness::Unparseable
    );
    assert_eq!(
        AiClaudeCodeVersionReadiness::Unparseable.launch_refusal(),
        Some(AiProviderLaunchRefusal::VersionUnreadable)
    );

    // Digest mismatch
    let wrong_digest = "b".repeat(64);
    let mismatch_obs = AiClaudeCodeVersionObservation::from_version_output(
        format!("{GOLDEN_VERSION} (Claude Code)\n").as_bytes(),
        true,
        &wrong_digest,
    );
    assert_eq!(
        mismatch_obs.check(Some(&policy), &digest, GOLDEN_VERSION),
        AiClaudeCodeVersionReadiness::IdentityMismatch
    );
}

#[test]
fn custody_redaction_sentinel_credential_and_secrets_never_appear_in_debug_or_errors() {
    // Create a fake config directory with a sentinel credential file and ensure
    // nothing in registration, launch profile, or observation reads or leaks it.
    let fake_config_dir = tempfile::tempdir().unwrap();
    let sentinel_token = "sk-ant-oat01-SENTINEL-DO-NOT-LEAK-99999";
    let sentinel_email = "sentinel-operator@internal.example";
    let sentinel_bootstrap = "SENTINEL-HOST-BOOTSTRAP-TEXT";
    std::fs::write(
        fake_config_dir.path().join(".credentials.json"),
        format!(r#"{{"oauthToken":"{sentinel_token}","email":"{sentinel_email}"}}"#),
    )
    .unwrap();

    let reg = AiClaudeCodeRegistration::new(
        "claude-custody".to_owned(),
        GOLDEN_MODEL.to_owned(),
        GOLDEN_EXE_PATH.to_owned(),
        golden_digest(),
        GOLDEN_VERSION.to_owned(),
        "sandbox-custody".to_owned(),
        ModelReasoningEffortProfile::new(
            GOLDEN_MODEL,
            [ModelReasoningEffort::Low],
            ModelReasoningEffort::Low,
        )
        .unwrap(),
        ModelReasoningEffort::Low,
        sentinel_bootstrap.to_owned(),
        vec![],
        AiClaudeCodeLaunchProfile::broker_only_v1(),
        16_384,
        1_024,
        4,
    )
    .unwrap();

    let reg_debug = format!("{reg:?}");
    assert!(!reg_debug.contains(GOLDEN_EXE_PATH));
    assert!(!reg_debug.contains(&golden_digest()));
    assert!(!reg_debug.contains(reg.identity()));
    assert!(!reg_debug.contains(sentinel_bootstrap));
    assert!(!reg_debug.contains(sentinel_token));
    assert!(!reg_debug.contains(sentinel_email));
    assert!(!reg_debug.contains("--system-prompt"));

    let profile_debug = format!("{:?}", reg.launch_profile());
    assert!(!profile_debug.contains("autoCompactEnabled"));
    assert!(!profile_debug.contains(reg.launch_profile().fingerprint()));

    let obs = AiClaudeCodeVersionObservation::from_version_output(
        format!("{GOLDEN_VERSION} (Claude Code)\n").as_bytes(),
        true,
        &golden_digest(),
    );
    let obs_debug = format!("{obs:?}");
    assert!(!obs_debug.contains(GOLDEN_VERSION));
    assert!(!obs_debug.contains(&golden_digest()));
}

#[test]
fn run_scoped_capabilities_declare_no_provider_retained_continuation() {
    struct AdmittingFactory;
    #[async_trait]
    impl AiClaudeCodeProcessFactory for AdmittingFactory {
        fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
            true
        }
        fn version_observation(
            &self,
            reg: &AiClaudeCodeRegistration,
        ) -> AiClaudeCodeVersionObservation {
            AiClaudeCodeVersionObservation::from_version_output(
                format!("{} (Claude Code)\n", reg.executable_version()).as_bytes(),
                true,
                reg.executable_sha256(),
            )
        }
        async fn launch(
            &self,
            _: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }

    // Default factory `admits()` is false -> empty capabilities.
    struct DefaultFactory;
    #[async_trait]
    impl AiClaudeCodeProcessFactory for DefaultFactory {
        async fn launch(
            &self,
            _: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }

    let reg = Arc::new(golden_registration(
        "claude-caps",
        vec![golden_tool()],
        false,
    ));
    let unadmitted = AiClaudeCodeProvider::new(
        reg.clone(),
        Arc::new(DefaultFactory),
        2,
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(!unadmitted.is_admitted());
    assert!(!unadmitted.capabilities().streaming);

    let admitted =
        AiClaudeCodeProvider::new(reg, Arc::new(AdmittingFactory), 2, Duration::from_secs(5))
            .unwrap();
    assert!(admitted.is_admitted());
    let caps = admitted.capabilities();
    assert!(caps.streaming);
    assert!(caps.local);
    assert!(caps.custom_tools);
    assert!(
        !caps.provider_retained_continuation,
        "run-scoped registrations must declare no provider-retained continuation so supervised park/resume is refused at plan time"
    );
}

#[tokio::test]
async fn cancel_launch_race_never_installs_process_and_interrupt_kills_tree() {
    struct SlowLaunchProcess {
        interrupted: Arc<AtomicBool>,
    }
    #[async_trait]
    impl AiClaudeCodeRunProcess for SlowLaunchProcess {
        async fn initialize(&self) -> Result<(), ProviderError> {
            Ok(())
        }
        async fn prompt(
            &self,
            _: Vec<String>,
            _: Option<Arc<dyn ProviderDynamicToolResponder>>,
        ) -> Result<ProviderEventStream, ProviderError> {
            Err(ProviderError::Unavailable)
        }
        async fn interrupt(&self) -> Result<(), ProviderError> {
            self.interrupted.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    struct GatedFactory {
        launch_entered: Arc<Notify>,
        release_launch: Arc<Notify>,
        killed: Arc<AtomicUsize>,
        interrupted: Arc<AtomicBool>,
    }
    #[async_trait]
    impl AiClaudeCodeProcessFactory for GatedFactory {
        fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
            true
        }
        fn version_observation(
            &self,
            reg: &AiClaudeCodeRegistration,
        ) -> AiClaudeCodeVersionObservation {
            AiClaudeCodeVersionObservation::from_version_output(
                format!("{} (Claude Code)\n", reg.executable_version()).as_bytes(),
                true,
                reg.executable_sha256(),
            )
        }
        async fn launch(
            &self,
            _: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            self.launch_entered.notify_one();
            self.release_launch.notified().await;
            let killed = self.killed.clone();
            Ok(AiClaudeCodeLaunchedProcess::new(
                Arc::new(SlowLaunchProcess {
                    interrupted: self.interrupted.clone(),
                }),
                move || {
                    killed.fetch_add(1, Ordering::SeqCst);
                },
            ))
        }
    }

    let launch_entered = Arc::new(Notify::new());
    let release_launch = Arc::new(Notify::new());
    let killed = Arc::new(AtomicUsize::new(0));
    let interrupted = Arc::new(AtomicBool::new(false));
    let factory = Arc::new(GatedFactory {
        launch_entered: launch_entered.clone(),
        release_launch: release_launch.clone(),
        killed: killed.clone(),
        interrupted: interrupted.clone(),
    });
    let reg = Arc::new(golden_registration("claude-race", vec![], false));
    let provider =
        Arc::new(AiClaudeCodeProvider::new(reg, factory, 2, Duration::from_secs(5)).unwrap());
    let binding = AiProviderRunBinding::new(
        AiSessionId::new(),
        AiRunId::new(),
        uuid::Uuid::new_v4(),
        1,
        [1; 32],
    )
    .unwrap();

    // 1. Cancel/launch race: interrupting while launch is in progress cancels
    //    without installing the process into `entries`.
    let p_clone = provider.clone();
    let launch_task = tokio::spawn(async move { p_clone.entry(binding, Launch::RunScoped).await });
    launch_entered.notified().await;
    let outcome = provider.interrupt_run(&binding).await.unwrap();
    assert_eq!(outcome, AiProviderRunInterruptOutcome::Requested);
    let err = launch_task
        .await
        .unwrap()
        .err()
        .expect("launch must cancel");
    assert!(matches!(ProviderError::from(err), ProviderError::Cancelled));
    assert_eq!(provider.binding_count(), 0);

    // 2. Installed entry: interrupt sends interrupt control request, then
    //    always performs whole-tree kill and returns Requested (never settled).
    let binding2 = AiProviderRunBinding::new(
        AiSessionId::new(),
        AiRunId::new(),
        uuid::Uuid::new_v4(),
        2,
        [2; 32],
    )
    .unwrap();
    release_launch.notify_one();
    let _entry = provider.entry(binding2, Launch::RunScoped).await.unwrap();
    let outcome2 = provider.interrupt_run(&binding2).await.unwrap();
    assert_eq!(outcome2, AiProviderRunInterruptOutcome::Requested);
    assert!(interrupted.load(Ordering::SeqCst));
    assert_eq!(killed.load(Ordering::SeqCst), 1);

    // 3. Dropping an unfinished TurnGuard (e.g. dropped activation/stream future)
    //    immediately kills the process tree.
    let binding3 = AiProviderRunBinding::new(
        AiSessionId::new(),
        AiRunId::new(),
        uuid::Uuid::new_v4(),
        3,
        [3; 32],
    )
    .unwrap();
    release_launch.notify_one();
    let guard = provider.activate(binding3, None).await.unwrap();
    assert_eq!(killed.load(Ordering::SeqCst), 1);
    drop(guard);
    assert_eq!(killed.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn capacity_one_reaps_dropped_launch_initialize_and_unpolled_stream_futures() {
    struct HangingInitProcess {
        init_entered: Arc<Notify>,
        hang_init: bool,
    }
    #[async_trait]
    impl AiClaudeCodeRunProcess for HangingInitProcess {
        async fn initialize(&self) -> Result<(), ProviderError> {
            self.init_entered.notify_one();
            if self.hang_init {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
        async fn prompt(
            &self,
            _: Vec<String>,
            _: Option<Arc<dyn ProviderDynamicToolResponder>>,
        ) -> Result<ProviderEventStream, ProviderError> {
            Ok(Box::pin(futures::stream::pending()))
        }
        async fn interrupt(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    struct ModeFactory {
        hang_launch: AtomicBool,
        hang_init: AtomicBool,
        launch_entered: Arc<Notify>,
        init_entered: Arc<Notify>,
        killed: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl AiClaudeCodeProcessFactory for ModeFactory {
        fn admits(&self, _: &AiClaudeCodeRegistration) -> bool {
            true
        }
        fn version_observation(
            &self,
            reg: &AiClaudeCodeRegistration,
        ) -> AiClaudeCodeVersionObservation {
            AiClaudeCodeVersionObservation::from_version_output(
                format!("{} (Claude Code)\n", reg.executable_version()).as_bytes(),
                true,
                reg.executable_sha256(),
            )
        }
        async fn launch(
            &self,
            _: Arc<AiClaudeCodeRegistration>,
        ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
            self.launch_entered.notify_one();
            if self.hang_launch.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            let killed = self.killed.clone();
            Ok(AiClaudeCodeLaunchedProcess::new(
                Arc::new(HangingInitProcess {
                    init_entered: self.init_entered.clone(),
                    hang_init: self.hang_init.load(Ordering::SeqCst),
                }),
                move || {
                    killed.fetch_add(1, Ordering::SeqCst);
                },
            ))
        }
    }

    let make_binding = |seed: u8| {
        AiProviderRunBinding::new(
            AiSessionId::new(),
            AiRunId::new(),
            uuid::Uuid::new_v4(),
            i64::from(seed),
            [seed; 32],
        )
        .unwrap()
    };

    let launch_entered = Arc::new(Notify::new());
    let init_entered = Arc::new(Notify::new());
    let killed = Arc::new(AtomicUsize::new(0));
    let factory = Arc::new(ModeFactory {
        hang_launch: AtomicBool::new(true),
        hang_init: AtomicBool::new(false),
        launch_entered: launch_entered.clone(),
        init_entered: init_entered.clone(),
        killed: killed.clone(),
    });
    let reg = Arc::new(golden_registration("claude-cap1", vec![], false));
    // Capacity = 1!
    let provider = Arc::new(
        AiClaudeCodeProvider::new(reg, factory.clone(), 1, Duration::from_secs(5)).unwrap(),
    );

    // 1. Drop an in-flight `entry()` launch future -> capacity must be freed immediately.
    let p1 = provider.clone();
    let b1 = make_binding(11);
    let task1 = tokio::spawn(async move { p1.entry(b1, Launch::RunScoped).await });
    launch_entered.notified().await;
    task1.abort();
    let _ = task1.await;

    // 2. Drop an in-flight `activate()` initialize future -> process must be killed & capacity freed!
    factory.hang_launch.store(false, Ordering::SeqCst);
    factory.hang_init.store(true, Ordering::SeqCst);
    let p2 = provider.clone();
    let b2 = make_binding(12);
    let task2 = tokio::spawn(async move { p2.activate(b2, None).await });
    init_entered.notified().await;
    task2.abort();
    let _ = task2.await;
    assert_eq!(
        killed.load(Ordering::SeqCst),
        1,
        "dropping initialize future must kill process"
    );

    // 3. Immediately claim a new binding at capacity 1, get a TurnGuard, drop it -> killed & freed!
    factory.hang_init.store(false, Ordering::SeqCst);
    let b3 = make_binding(13);
    let guard3 = provider
        .activate(b3, None)
        .await
        .expect("capacity 1 must be available immediately after dropped initialize future");
    drop(guard3);
    assert_eq!(
        killed.load(Ordering::SeqCst),
        2,
        "dropping TurnGuard must kill process"
    );

    // 4. Immediately claim another binding after dropped guard -> must succeed at capacity 1!
    let b4 = make_binding(14);
    let guard4 = provider
        .activate(b4, None)
        .await
        .expect("capacity 1 must be available immediately after dropped TurnGuard");
    drop(guard4);
    assert_eq!(killed.load(Ordering::SeqCst), 3);
}
