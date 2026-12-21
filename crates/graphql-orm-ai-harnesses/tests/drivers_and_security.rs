//! Regression and security tests for local-CLI harness drivers, verified CLI
//! command tables, credential preservation, process-group timeout cleanup,
//! symlink/directory-chain hardening, update verification, and quota consent
//! race safety (B1-B4, S3-S5).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agql_auth::{AuthPrincipal, AuthUser};
use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAccountService, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessCapabilitiesView, AiHarnessControlPlaneAccessPolicy,
    AiHarnessControlPlaneAction, AiHarnessCredentialOwner, AiHarnessDiscoveryService,
    AiHarnessDriverKind, AiHarnessInstallOrigin, AiHarnessInstanceId, AiHarnessMaintenanceService,
    AiHarnessModelCatalogEntry, AiHarnessModelCatalogService, AiHarnessQuotaService,
    AiHarnessQuotaSnapshot, AiHarnessQuotaUpdate, AiHarnessReadiness, AiHarnessUpdateArgvPlan,
    AiHarnessUsageAccess, AiQuotaPatch, AiQuotaUnavailableReason, AiQuotaWindow, AiQuotaWindowKind,
    AiScope, DenyAllAiHarnessControlPlaneAccessPolicy, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES,
    pool_harness_quotas,
};
use graphql_orm_ai_harnesses::{
    ANTIGRAVITY_REVIEWED_COMMANDS, AiHarnessCommandLimits, AiHarnessCommandOutput,
    AiHarnessCommandRequest, AiHarnessCommandRunner, AiHarnessInstanceConfig,
    AntigravityHarnessDriver, CLAUDE_CODE_REVIEWED_COMMANDS, CODEX_REVIEWED_COMMANDS,
    ClaudeCodeHarnessDriver, CodexHarnessDriver, DriverAccountProbe, DriverAuthStepResult,
    DriverDiscoveryProbe, GROK_ACP_REVIEWED_COMMANDS, LocalHarnessControlPlaneHost,
    LocalHarnessDriver, LocalHarnessDriverRegistry, ReviewedCliCommands, TokioHarnessCommandRunner,
    detect_install_origin, sanitize_terminal_excerpt, sha256_file_bounded,
    verify_executable_on_disk,
};
use secrecy::SecretString;
use tempfile::tempdir;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

fn admin_principal() -> AuthPrincipal {
    AuthPrincipal::from(AuthUser::new("admin-user", Uuid::new_v4()).with_roles(["ai-admin"]))
}

fn test_scope() -> AiScope {
    AiScope::new("org", "acme-workspace")
}

struct AllowAllPolicy;

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for AllowAllPolicy {
    async fn can_access_harness(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _instance_id: Option<&AiHarnessInstanceId>,
        _action: AiHarnessControlPlaneAction,
    ) -> bool {
        true
    }
}

struct RecordingRunner {
    calls: Mutex<Vec<AiHarnessCommandRequest>>,
    version_counter: AtomicUsize,
    versions: Vec<String>,
    update_gate: Option<Arc<Notify>>,
    update_started: Option<Arc<Notify>>,
    update_writes_bytes: Option<(PathBuf, Vec<u8>)>,
    logout_removes: Option<PathBuf>,
}

impl RecordingRunner {
    fn new(versions: Vec<&str>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            version_counter: AtomicUsize::new(0),
            versions: versions.into_iter().map(str::to_owned).collect(),
            update_gate: None,
            update_started: None,
            update_writes_bytes: None,
            logout_removes: None,
        }
    }
}

#[async_trait]
impl AiHarnessCommandRunner for RecordingRunner {
    async fn run(
        &self,
        request: AiHarnessCommandRequest,
    ) -> Result<AiHarnessCommandOutput, AiError> {
        self.calls.lock().await.push(request.clone());

        if request.args.first().map(String::as_str) == Some("--version") {
            if request
                .executable
                .file_name()
                .and_then(|name| name.to_str())
                == Some("claude-shim")
            {
                return Ok(AiHarnessCommandOutput {
                    exit_code: Some(0),
                    success: true,
                    stdout: "claude 1.0.0\n".to_owned(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                });
            }
            let idx = self.version_counter.fetch_add(1, Ordering::SeqCst);
            let version = self
                .versions
                .get(idx)
                .or_else(|| self.versions.last())
                .cloned()
                .unwrap_or_else(|| "1.0.0".to_owned());
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(0),
                success: true,
                stdout: format!("codex-cli {version}\n"),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }

        if request.args == ["auth", "status", "--json"] {
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(0),
                success: true,
                stdout: r#"{"loggedIn":true,"email":"dev@example.com","subscriptionType":"max"}"#
                    .to_owned(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }

        if request.args == ["login", "status"] {
            let logged_out = self
                .logout_removes
                .as_ref()
                .is_some_and(|path| !path.exists());
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(if logged_out { 1 } else { 0 }),
                success: !logged_out,
                stdout: if logged_out {
                    "Not logged in\n".to_owned()
                } else {
                    "Logged in using ChatGPT\n".to_owned()
                },
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }

        if request.args == ["logout"] || request.args == ["auth", "logout"] {
            if let Some(path) = &self.logout_removes {
                let _ = fs::remove_file(path);
            }
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(0),
                success: true,
                stdout: "logged out\n".to_owned(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }

        if let Some(started) = &self.update_started {
            started.notify_one();
        }
        if let Some(gate) = &self.update_gate {
            gate.notified().await;
        }
        if let Some((path, bytes)) = &self.update_writes_bytes {
            fs::write(path, bytes).expect("write updated binary");
        }
        Ok(AiHarnessCommandOutput {
            exit_code: Some(0),
            success: true,
            stdout: "updated ok\n".to_owned(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        })
    }
}

fn write_fake_elf_binary(path: &Path, payload: &[u8]) {
    let mut bytes = vec![0x7F, b'E', b'L', b'F'];
    bytes.extend_from_slice(payload);
    fs::write(path, bytes).expect("write fake ELF binary");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod 755");
    }
}

#[test]
fn registry_contains_all_four_builtin_drivers_and_rejects_duplicates() {
    let mut registry = LocalHarnessDriverRegistry::with_builtin_drivers();
    let kinds = registry.driver_kinds();
    assert_eq!(
        kinds,
        vec![
            AiHarnessDriverKind::antigravity(),
            AiHarnessDriverKind::claude_code(),
            AiHarnessDriverKind::codex(),
            AiHarnessDriverKind::grok_acp(),
        ]
    );
    let duplicate = registry.register(Arc::new(CodexHarnessDriver::new()));
    assert!(matches!(duplicate, Err(AiError::AlreadyExists(_))));
}

/// B1 & B2 regression test: real vendor credential files MUST remain
/// byte-for-byte identical after every auth flow call, and no driver may
/// fabricate OAuth URLs or locally generated device codes.
#[tokio::test]
async fn vendor_credential_files_are_byte_identical_after_every_auth_call_and_no_fake_oauth() {
    let dir = tempdir().expect("tempdir");
    let codex_home = dir.path().join("codex-home");
    let claude_home = dir.path().join("claude-home");
    let antigravity_home = dir.path().join("antigravity-home");
    let grok_home = dir.path().join("grok-home");
    fs::create_dir_all(&codex_home).unwrap();
    fs::create_dir_all(&claude_home).unwrap();
    fs::create_dir_all(&antigravity_home).unwrap();
    fs::create_dir_all(&grok_home).unwrap();

    let codex_bytes =
        br#"{"tokens":{"access_token":"REAL-ACCESS","refresh_token":"REAL-REFRESH"}}"#;
    let claude_bytes = br#"{"claudeAiOauth":{"accessToken":"REAL-CLAUDE-ACCESS","refreshToken":"REAL-CLAUDE-REFRESH","subscriptionType":"max"}}"#;
    let antigravity_bytes = br#"{"access_token":"REAL-AGY-TOKEN"}"#;
    let grok_bytes = br#"{"https://accounts.example::00000000-0000-4000-8000-000000000001":{"auth_mode":"oauth","coding_data_retention_opt_out":false,"coding_data_team":"team-demo","create_time":"2026-01-01T00:00:00Z","email":"grok-dev@example.com","expires_at":"2026-12-31T00:00:00Z","first_name":"Dev","key":"dummy-grok-key","last_name":"User","oidc_client_id":"dummy-client","oidc_issuer":"https://accounts.example","principal_id":"00000000-0000-4000-8000-000000000001","principal_type":"user","profile_image_asset_id":"","refresh_token":"dummy-grok-refresh","team_id":"team-demo","team_zero_data_retention":false,"user_id":"00000000-0000-4000-8000-000000000001"}}"#;

    let codex_auth_path = codex_home.join("auth.json");
    let claude_auth_path = claude_home.join(".credentials.json");
    let antigravity_auth_path = antigravity_home.join("credentials.json");
    let grok_auth_path = grok_home.join("auth.json");

    fs::write(&codex_auth_path, codex_bytes).unwrap();
    fs::write(&claude_auth_path, claude_bytes).unwrap();
    fs::write(&antigravity_auth_path, antigravity_bytes).unwrap();
    fs::write(&grok_auth_path, grok_bytes).unwrap();

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_command_runner(Arc::new(RecordingRunner::new(vec!["0.174.0"])))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-1").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex 1",
            )
            .unwrap()
            .with_profile_dir(&codex_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("claude-1").unwrap(),
                AiHarnessDriverKind::claude_code(),
                "Claude 1",
            )
            .unwrap()
            .with_profile_dir(&claude_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("antigravity-1").unwrap(),
                AiHarnessDriverKind::antigravity(),
                "Antigravity 1",
            )
            .unwrap(),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-1").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok 1",
            )
            .unwrap()
            .with_profile_dir(&grok_home),
        )
        .build()
        .expect("build host");

    let principal = admin_principal();
    let scope = test_scope();

    // Discovery must truthfully report capabilities on all 4 drivers
    let harnesses = host
        .list_harnesses(&principal, scope.clone())
        .await
        .expect("list harnesses");
    assert_eq!(harnesses.len(), 4);
    for harness in &harnesses {
        assert!(
            !harness.capabilities.supports_interactive_login,
            "{} must not advertise unsupported interactive login",
            harness.instance_id
        );
        assert!(
            !harness.capabilities.supports_model_catalog,
            "{} must not advertise unsupported model catalog",
            harness.instance_id
        );
        assert!(
            !harness.capabilities.supports_quota_probe,
            "{} must not advertise unsupported quota probe",
            harness.instance_id
        );
        if harness.instance_id == "antigravity-1" {
            assert!(
                !harness.capabilities.supports_account_status,
                "unverified antigravity must report supports_account_status = false"
            );
        } else {
            assert!(
                harness.capabilities.supports_account_status,
                "{} should support read-only account status",
                harness.instance_id
            );
        }
    }

    // Every auth flow call must fail closed (never fabricate OAuth URLs/device codes or fake success)
    for id_str in ["codex-1", "claude-1", "antigravity-1", "grok-1"] {
        let id = AiHarnessInstanceId::new(id_str).unwrap();

        if id_str == "antigravity-1" {
            // R2-B2: Antigravity account status is unverified -> fails closed as unsupported
            assert!(matches!(
                host.account_status(&principal, scope.clone(), id.clone())
                    .await,
                Err(AiError::InvalidConfiguration(_))
            ));
        } else {
            // R2-B2: Grok reads $GROK_HOME/auth.json; Codex reads auth.json; Claude reads .credentials.json
            let status = host
                .account_status(&principal, scope.clone(), id.clone())
                .await
                .expect("read-only account status succeeds");
            assert!(
                status.signed_in,
                "{id_str} should detect existing real credentials read-only"
            );
            assert_eq!(
                status.credential_owner,
                AiHarnessCredentialOwner::HarnessProfileDir
            );
            if id_str == "grok-1" {
                assert_eq!(
                    status.account_label.as_deref(),
                    Some("grok-dev@example.com"),
                    "grok should surface sanitized non-secret email label from real auth.json"
                );
            }
        }

        assert!(
            matches!(
                host.start_auth_flow(&principal, scope.clone(), id.clone())
                    .await,
                Err(AiError::InvalidConfiguration(_))
            ),
            "{id_str} start_auth_flow must fail closed as unsupported"
        );
        assert!(
            host.submit_auth_callback(
                &principal,
                scope.clone(),
                id.clone(),
                AiHarnessAuthCallbackSubmission::new(
                    "flow-any",
                    SecretString::from("not-a-real-code".to_owned()),
                )
                .unwrap(),
            )
            .await
            .is_err(),
            "{id_str} submit_auth_callback must fail closed"
        );
        assert!(
            host.submit_auth_credentials(
                &principal,
                scope.clone(),
                id.clone(),
                "flow-any".to_owned(),
                vec![
                    AiHarnessAuthCredentialEntry::new(
                        "api_key",
                        SecretString::from("sk-test-never-discarded".to_owned()),
                    )
                    .unwrap(),
                ],
            )
            .await
            .is_err(),
            "{id_str} submit_auth_credentials must fail closed"
        );
        assert!(
            host.cancel_auth_flow(&principal, scope.clone(), id.clone(), None)
                .await
                .is_err(),
            "{id_str} cancel_auth_flow on idle must fail closed"
        );
        // Without a configured installed vendor binary, sign_out must fail closed and NOT delete files
        assert!(
            matches!(
                host.sign_out(&principal, scope.clone(), id.clone()).await,
                Err(AiError::InvalidConfiguration(_))
            ),
            "{id_str} sign_out without installed vendor CLI must fail closed"
        );
    }

    // CRITICAL B1 invariant: every vendor credential file is byte-for-byte identical
    assert_eq!(fs::read(&codex_auth_path).unwrap(), codex_bytes);
    assert_eq!(fs::read(&claude_auth_path).unwrap(), claude_bytes);
    assert_eq!(fs::read(&antigravity_auth_path).unwrap(), antigravity_bytes);
    assert_eq!(fs::read(&grok_auth_path).unwrap(), grok_bytes);
}

/// B3 regression test: verified CLI command tables only, no invented commands
/// (`codex upgrade`, `codex status --json`, `claude usage --json`,
/// `antigravity quota --json`), Npm stays manual-only, and Antigravity cannot
/// auto-update.
#[tokio::test]
async fn reviewed_cli_commands_are_verified_and_quota_probe_never_spawns_invented_commands() {
    // Verified command table assertions
    assert_eq!(CODEX_REVIEWED_COMMANDS.native_update, Some(&["update"][..]));
    assert_eq!(
        CODEX_REVIEWED_COMMANDS.auth_status,
        Some(&["login", "status"][..])
    );
    assert_eq!(CODEX_REVIEWED_COMMANDS.logout, Some(&["logout"][..]));
    assert_eq!(
        CLAUDE_CODE_REVIEWED_COMMANDS.native_update,
        Some(&["update"][..])
    );
    assert_eq!(
        CLAUDE_CODE_REVIEWED_COMMANDS.auth_status,
        Some(&["auth", "status", "--json"][..])
    );
    assert_eq!(
        CLAUDE_CODE_REVIEWED_COMMANDS.logout,
        Some(&["auth", "logout"][..])
    );
    assert_eq!(
        GROK_ACP_REVIEWED_COMMANDS.native_update,
        Some(&["update"][..])
    );
    assert_eq!(GROK_ACP_REVIEWED_COMMANDS.logout, Some(&["logout"][..]));
    assert_eq!(ANTIGRAVITY_REVIEWED_COMMANDS.version, &[] as &[&str]);
    assert_eq!(ANTIGRAVITY_REVIEWED_COMMANDS.native_update, None);
    assert_eq!(ANTIGRAVITY_REVIEWED_COMMANDS.logout, None);

    let dir = tempdir().expect("tempdir");
    let codex_bin = dir.path().join("codex");
    let claude_bin = dir.path().join("claude");
    let agy_bin = dir.path().join("antigravity");
    let grok_bin = dir.path().join("grok");
    write_fake_elf_binary(&codex_bin, b"codex");
    write_fake_elf_binary(&claude_bin, b"claude");
    write_fake_elf_binary(&agy_bin, b"agy");
    write_fake_elf_binary(&grok_bin, b"grok");

    // Codex NativeInstaller builds `codex update` (never `upgrade`)
    let codex_cfg = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("codex-1").unwrap(),
        AiHarnessDriverKind::codex(),
        "Codex",
    )
    .unwrap()
    .with_executable_path(&codex_bin)
    .with_auto_update(true);
    let codex_plan = CodexHarnessDriver::new()
        .build_update_plan(&codex_cfg, AiHarnessInstallOrigin::NativeInstaller)
        .unwrap()
        .expect("codex native plan");
    assert_eq!(codex_plan.args(), &["update"]);

    // Npm installs remain manual-only (S4)
    assert!(
        CodexHarnessDriver::new()
            .build_update_plan(&codex_cfg, AiHarnessInstallOrigin::Npm)
            .unwrap()
            .is_none()
    );
    assert!(
        ClaudeCodeHarnessDriver::new()
            .build_update_plan(&codex_cfg, AiHarnessInstallOrigin::Npm)
            .unwrap()
            .is_none()
    );

    // Antigravity is unverified -> never builds an auto-update plan and rejects allow_auto_update
    let agy_cfg = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("agy-1").unwrap(),
        AiHarnessDriverKind::antigravity(),
        "Antigravity",
    )
    .unwrap()
    .with_executable_path(&agy_bin);
    assert!(
        AntigravityHarnessDriver::new()
            .build_update_plan(&agy_cfg, AiHarnessInstallOrigin::NativeInstaller)
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        agy_cfg.clone().with_auto_update(true).validate(),
        Err(AiError::InvalidConfiguration(_))
    ));

    // Quota probe across all 4 drivers spawns ZERO subprocesses and returns Unsupported
    let spy = Arc::new(RecordingRunner::new(vec!["1.0.0"]));
    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_command_runner(spy.clone())
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-q").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Q",
            )
            .unwrap()
            .with_executable_path(&codex_bin)
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("claude-q").unwrap(),
                AiHarnessDriverKind::claude_code(),
                "Claude Q",
            )
            .unwrap()
            .with_executable_path(&claude_bin)
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("agy-q").unwrap(),
                AiHarnessDriverKind::antigravity(),
                "Agy Q",
            )
            .unwrap()
            .with_executable_path(&agy_bin),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-q").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Q",
            )
            .unwrap()
            .with_executable_path(&grok_bin)
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .build()
        .expect("build host");

    let principal = admin_principal();
    let scope = test_scope();

    for id in ["codex-q", "claude-q", "agy-q", "grok-q"] {
        let quota_result = host
            .quota_snapshot(
                &principal,
                scope.clone(),
                AiHarnessInstanceId::new(id).unwrap(),
            )
            .await;
        if id == "agy-q" {
            // Antigravity hard-refuses quota probing completely.
            assert!(matches!(
                quota_result,
                Err(AiError::InvalidConfiguration(_))
            ));
        } else {
            let snap = quota_result.expect("quota snapshot");
            assert_eq!(
                snap.unavailable,
                Some(AiQuotaUnavailableReason::Unsupported)
            );
            assert!(snap.windows.is_empty());
        }

        // Built-in list_models must fail closed honestly (B4)
        assert!(matches!(
            host.list_models(
                &principal,
                scope.clone(),
                AiHarnessInstanceId::new(id).unwrap(),
            )
            .await,
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    // Verify no invented quota command was ever invoked
    let recorded = spy.calls.lock().await;
    for call in recorded.iter() {
        assert_ne!(call.args, vec!["status", "--json"]);
        assert_ne!(call.args, vec!["usage", "--json"]);
        assert_ne!(call.args, vec!["quota", "--json"]);
        assert_ne!(call.args, vec!["upgrade"]);
    }
}

/// S3 & S4 regression test: install-origin detection, symlink target & ancestor
/// directory-chain world-writable checks, and U+2028/U+2029 rejection.
#[test]
fn install_origin_directory_chain_hardening_and_unicode_line_separators() {
    let dir = tempdir().expect("tempdir");

    // S3: U+2028 and U+2029 are rejected in display names and versions, and stripped from excerpts
    assert!(
        AiHarnessInstanceConfig::new(
            AiHarnessInstanceId::new("codex-sep").unwrap(),
            AiHarnessDriverKind::codex(),
            "Bad\u{2028}Name",
        )
        .is_err()
    );
    assert!(
        AiHarnessInstanceConfig::new(
            AiHarnessInstanceId::new("codex-sep").unwrap(),
            AiHarnessDriverKind::codex(),
            "Bad\u{2029}Name",
        )
        .is_err()
    );
    let (cleaned, truncated) = sanitize_terminal_excerpt(
        "\x1b[31mHi\x1b[0m\u{2028}line\u{2029}\u{202E}ok\r\n\t2\0",
        1024,
    );
    assert!(!truncated);
    assert_eq!(cleaned, "Hilineok\n\t2");
    let huge = "a".repeat(MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES + 200);
    let (tail, was_truncated) =
        sanitize_terminal_excerpt(&huge, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES + 100);
    assert!(was_truncated);
    assert_eq!(tail.len(), MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES);

    // Fake native ELF binary -> NativeInstaller
    let native_bin = dir.path().join("codex");
    write_fake_elf_binary(&native_bin, b"v1");
    assert_eq!(
        detect_install_origin(&native_bin, None),
        AiHarnessInstallOrigin::NativeInstaller
    );
    assert!(verify_executable_on_disk(&native_bin, true).is_ok());

    // Wrapper script -> WrapperScript (manual-only)
    let wrapper_bin = dir.path().join("codex-wrapper");
    fs::write(&wrapper_bin, "#!/bin/sh\necho 1.0.0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert_eq!(
        detect_install_origin(&wrapper_bin, None),
        AiHarnessInstallOrigin::WrapperScript
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        // Symlink pointing to target inside a world-writable directory must be
        // refused even when require_no_symlink = false (S4)
        let ww_target_dir = dir.path().join("ww-target");
        fs::create_dir_all(&ww_target_dir).unwrap();
        fs::set_permissions(&ww_target_dir, fs::Permissions::from_mode(0o777)).unwrap();
        let target_in_ww = ww_target_dir.join("codex-real");
        write_fake_elf_binary(&target_in_ww, b"real");

        let safe_dir = dir.path().join("safe-bin");
        fs::create_dir_all(&safe_dir).unwrap();
        fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o700)).unwrap();
        let link_in_safe = safe_dir.join("codex-link");
        symlink(&target_in_ww, &link_in_safe).unwrap();
        assert!(verify_executable_on_disk(&link_in_safe, false).is_err());

        // Non-sticky world-writable ancestor directory must be refused (S4)
        let ww_ancestor = dir.path().join("ww-ancestor");
        let nested_safe = ww_ancestor.join("inner");
        fs::create_dir_all(&nested_safe).unwrap();
        fs::set_permissions(&ww_ancestor, fs::Permissions::from_mode(0o777)).unwrap();
        fs::set_permissions(&nested_safe, fs::Permissions::from_mode(0o700)).unwrap();
        let bin_under_ww_ancestor = nested_safe.join("codex");
        write_fake_elf_binary(&bin_under_ww_ancestor, b"nested");
        assert!(verify_executable_on_disk(&bin_under_ww_ancestor, true).is_err());

        // sha256_file_bounded refuses symlinks via O_NOFOLLOW
        let safe_link = safe_dir.join("sha-link");
        symlink(&native_bin, &safe_link).unwrap();
        assert!(sha256_file_bounded(&safe_link, 1024 * 1024).is_err());
    }
}

/// B3 & S4 regression test: `TokioHarnessCommandRunner` runs children in an
/// empty temporary working directory (never the server's CWD), clears env, and
/// kills the entire process group (including grandchildren) on timeout.
#[cfg(unix)]
#[tokio::test]
async fn tokio_command_runner_uses_empty_working_dir_and_kills_process_group_on_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("tempdir");
    let cwd_script = dir.path().join("check-cwd");
    fs::write(
        &cwd_script,
        "#!/bin/sh\npwd\nls -A | wc -l\nprintf 'LEAK=%s\\n' \"$SUPER_SECRET_PARENT\"\n",
    )
    .unwrap();
    fs::set_permissions(&cwd_script, fs::Permissions::from_mode(0o755)).unwrap();

    let runner = TokioHarnessCommandRunner;
    let output = runner
        .run(AiHarnessCommandRequest {
            executable: cwd_script,
            args: Vec::new(),
            env: BTreeMap::new(),
            current_dir: None,
            timeout: Duration::from_secs(5),
            maximum_stdout_bytes: 1024,
            maximum_stderr_bytes: 1024,
        })
        .await
        .expect("run cwd script");
    assert!(output.success);
    let lines: Vec<&str> = output.stdout.lines().map(str::trim).collect();
    let server_cwd = std::env::current_dir().unwrap();
    assert_ne!(
        Path::new(lines[0]),
        server_cwd.as_path(),
        "child must never inherit server working directory"
    );
    assert_eq!(
        lines[1], "0",
        "ephemeral child working directory must be empty"
    );
    assert_eq!(lines[2], "LEAK=");

    // Process-group timeout kill test: spawn a child that spawns a background
    // grandchild (`sleep 30`), record grandchild PID atomically, and verify the
    // grandchild is terminated when the timeout fires.
    let pid_file = dir.path().join("grandchild.pid");
    let pid_tmp = dir.path().join("grandchild.pid.tmp");
    let group_script = dir.path().join("spawn-grandchild");
    fs::write(
        &group_script,
        format!(
            "#!/bin/sh\nsleep 30 &\necho $! > {} && mv {} {}\nwait\n",
            pid_tmp.display(),
            pid_tmp.display(),
            pid_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&group_script, fs::Permissions::from_mode(0o755)).unwrap();

    let timed_out = runner
        .run(AiHarnessCommandRequest {
            executable: group_script,
            args: Vec::new(),
            env: BTreeMap::new(),
            current_dir: None,
            timeout: Duration::from_secs(5),
            maximum_stdout_bytes: 1024,
            maximum_stderr_bytes: 1024,
        })
        .await;
    assert!(matches!(timed_out, Err(AiError::ProviderFailed)));

    let raw_pid = fs::read_to_string(&pid_file)
        .expect("grandchild PID file should have been written before timeout");
    let grandchild_pid: u32 = raw_pid
        .trim()
        .parse()
        .expect("grandchild PID file should contain a valid PID");
    // Give the kernel a generous window to reap the killed grandchild.
    let proc_dir = PathBuf::from(format!("/proc/{grandchild_pid}"));
    let reap_deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut alive = true;
    while std::time::Instant::now() < reap_deadline {
        if !proc_dir.exists() {
            alive = false;
            break;
        }
        // Treat zombie state as terminated too.
        if let Ok(stat) = fs::read_to_string(proc_dir.join("stat"))
            && stat.contains(") Z ")
        {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !alive,
        "grandchild process {grandchild_pid} survived process-group timeout kill"
    );

    // R2-S3: Cancelling/dropping an in-flight command future must also kill
    // the entire Unix process group (including grandchildren).
    let cancel_pid_file = dir.path().join("cancel-grandchild.pid");
    let cancel_pid_tmp = dir.path().join("cancel-grandchild.pid.tmp");
    let cancel_script = dir.path().join("spawn-cancel-grandchild");
    fs::write(
        &cancel_script,
        format!(
            "#!/bin/sh\nsleep 30 &\necho $! > {} && mv {} {}\nwait\n",
            cancel_pid_tmp.display(),
            cancel_pid_tmp.display(),
            cancel_pid_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&cancel_script, fs::Permissions::from_mode(0o755)).unwrap();

    let handle = tokio::spawn(async move {
        let runner = TokioHarnessCommandRunner;
        let _ = runner
            .run(AiHarnessCommandRequest {
                executable: cancel_script,
                args: Vec::new(),
                env: BTreeMap::new(),
                current_dir: None,
                timeout: Duration::from_secs(30),
                maximum_stdout_bytes: 1024,
                maximum_stderr_bytes: 1024,
            })
            .await;
    });

    // Wait until the grandchild PID file appears, then abort the task.
    let spawn_deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut grandchild_pid = None;
    while std::time::Instant::now() < spawn_deadline {
        if let Ok(text) = fs::read_to_string(&cancel_pid_file)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            grandchild_pid = Some(pid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let grandchild_pid =
        grandchild_pid.expect("cancel grandchild PID file did not appear before deadline");
    handle.abort();
    let _ = handle.await;

    let proc_dir = PathBuf::from(format!("/proc/{grandchild_pid}"));
    let cancel_reap_deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut alive = true;
    while std::time::Instant::now() < cancel_reap_deadline {
        if !proc_dir.exists() {
            alive = false;
            break;
        }
        if let Ok(stat) = fs::read_to_string(proc_dir.join("stat"))
            && stat.contains(") Z ")
        {
            alive = false;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !alive,
        "grandchild process {grandchild_pid} survived task cancellation drop"
    );
}

/// S4 & S5 regression test: `apply_update` verifies SHA-256, requires actual
/// version change (fails on no-op update), enforces single-flight locking,
/// uses `driver.profile_env_key()` without setting `HOME`, and delegates
/// `sign_out` strictly to vendor `logout`.
#[tokio::test]
async fn apply_update_requires_version_change_single_flight_no_home_override_and_vendor_logout() {
    let dir = tempdir().expect("tempdir");
    let codex_bin = dir.path().join("codex");
    write_fake_elf_binary(&codex_bin, b"binary-v1");
    let initial_sha = sha256_file_bounded(&codex_bin, 1024 * 1024).unwrap();

    let codex_home = dir.path().join("codex-home");
    fs::create_dir_all(&codex_home).unwrap();
    let auth_file = codex_home.join("auth.json");
    fs::write(&auth_file, r#"{"tokens":{"access_token":"REAL-TOKEN"}}"#).unwrap();

    let updated_payload = {
        let mut bytes = vec![0x7F, b'E', b'L', b'F'];
        bytes.extend_from_slice(b"binary-v2-upgraded");
        bytes
    };

    // 1. No-op update (version does not change: 0.174.0 -> 0.174.0) must FAIL (S4)
    let noop_runner = Arc::new(RecordingRunner::new(vec!["0.174.0", "0.174.0"]));
    let noop_host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_command_runner(noop_runner)
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-noop").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Noop",
            )
            .unwrap()
            .with_executable_path(&codex_bin)
            .with_profile_dir(&codex_home)
            .with_auto_update(true),
        )
        .build()
        .expect("build noop host");
    let noop_result = noop_host
        .apply_update(
            &admin_principal(),
            test_scope(),
            AiHarnessInstanceId::new("codex-noop").unwrap(),
        )
        .await;
    assert!(
        matches!(noop_result, Err(AiError::InvalidConfiguration(_))),
        "no-op update without version change must fail"
    );

    // 2. Real version transition (0.174.0 -> 0.175.0) + single-flight lock + no HOME override + vendor logout
    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let mut runner = RecordingRunner::new(vec!["0.174.0", "0.175.0"]);
    runner.update_gate = Some(Arc::clone(&gate));
    runner.update_started = Some(Arc::clone(&started));
    runner.update_writes_bytes = Some((codex_bin.clone(), updated_payload));
    runner.logout_removes = Some(auth_file.clone());
    let runner = Arc::new(runner);

    let host = Arc::new(
        LocalHarnessControlPlaneHost::builder()
            .with_access_policy(Arc::new(AllowAllPolicy))
            .with_command_runner(runner.clone())
            .with_command_limits(AiHarnessCommandLimits::default())
            .with_instance(
                AiHarnessInstanceConfig::new(
                    AiHarnessInstanceId::new("codex-native").unwrap(),
                    AiHarnessDriverKind::codex(),
                    "Codex Native",
                )
                .unwrap()
                .with_executable_path(&codex_bin)
                .with_profile_dir(&codex_home)
                .with_usage_access(AiHarnessUsageAccess::Allowed)
                .with_auto_update(true)
                .with_latest_known_version("0.175.0"),
            )
            .build()
            .expect("build host"),
    );

    let host_clone = Arc::clone(&host);
    let first_task = tokio::spawn(async move {
        host_clone
            .apply_update(
                &admin_principal(),
                test_scope(),
                AiHarnessInstanceId::new("codex-native").unwrap(),
            )
            .await
    });

    started.notified().await;
    let second_attempt = host
        .apply_update(
            &admin_principal(),
            test_scope(),
            AiHarnessInstanceId::new("codex-native").unwrap(),
        )
        .await;
    assert!(matches!(second_attempt, Err(AiError::Conflict)));

    // R2-S1: Revoking consent (Denied) must succeed immediately even while
    // `apply_update` holds the single-flight per-instance lock.
    let revoked_view = host
        .set_usage_access(
            &admin_principal(),
            test_scope(),
            AiHarnessInstanceId::new("codex-native").unwrap(),
            AiHarnessUsageAccess::Denied,
        )
        .await
        .expect("consent revocation must succeed during an active update");
    assert_eq!(revoked_view.usage_access, AiHarnessUsageAccess::Denied);
    assert_eq!(
        host.usage_access(&AiHarnessInstanceId::new("codex-native").unwrap())
            .await
            .unwrap(),
        AiHarnessUsageAccess::Denied
    );

    gate.notify_one();
    let outcome = first_task
        .await
        .expect("join")
        .expect("first update succeeds");
    assert_eq!(outcome.previous_version.as_deref(), Some("0.174.0"));
    assert_eq!(outcome.observed_version, "0.175.0");
    assert_ne!(outcome.observed_binary_sha256, initial_sha);
    assert_eq!(
        outcome.observed_binary_sha256,
        sha256_file_bounded(&codex_bin, 1024 * 1024).unwrap()
    );

    // R2-S2: Updater command args == ["update"], and NEITHER CODEX_HOME NOR
    // HOME is redirected to profile_dir.
    {
        let calls = runner.calls.lock().await;
        let update_call = calls
            .iter()
            .find(|c| c.args == vec!["update"])
            .expect("codex update call recorded");
        assert!(
            !update_call.env.contains_key("CODEX_HOME"),
            "updater must not redirect CODEX_HOME into the credential profile_dir"
        );
        assert!(
            !update_call.env.contains_key("HOME"),
            "updater must not hijack HOME to profile_dir"
        );
        assert!(
            !update_call.env.contains_key("PATH"),
            "native updater should not receive Mise's minimal PATH"
        );
    }

    // Vendor-delegated sign_out calls `codex logout`
    let signed_out = host
        .sign_out(
            &admin_principal(),
            test_scope(),
            AiHarnessInstanceId::new("codex-native").unwrap(),
        )
        .await
        .expect("vendor logout succeeds");
    assert!(!signed_out.signed_in);
    assert!(!auth_file.exists());
}

struct SlowQuotaDriver {
    probe_started: Arc<Notify>,
    probe_release: Arc<Notify>,
}

#[async_trait]
impl LocalHarnessDriver for SlowQuotaDriver {
    fn driver_kind(&self) -> AiHarnessDriverKind {
        AiHarnessDriverKind::new("slow-custom").unwrap()
    }

    fn default_binary_name(&self) -> &'static str {
        "slow-custom"
    }

    fn profile_env_key(&self) -> &'static str {
        "SLOW_CUSTOM_HOME"
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        ReviewedCliCommands {
            verified_cli_version: "test-1.0.0",
            version: &["--version"],
            native_update: None,
            auth_status: None,
            logout: None,
        }
    }

    async fn probe_discovery(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        Ok(DriverDiscoveryProbe {
            installed: true,
            observed_version: Some("1.0.0".to_owned()),
            install_origin: AiHarnessInstallOrigin::Unknown,
            capabilities: AiHarnessCapabilitiesView {
                supports_quota_probe: true,
                ..Default::default()
            },
        })
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        Ok(Vec::new())
    }

    fn build_update_plan(
        &self,
        _config: &AiHarnessInstanceConfig,
        _install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        Ok(None)
    }

    fn manual_update_command(&self, _install_origin: AiHarnessInstallOrigin) -> String {
        "manual".to_owned()
    }

    async fn probe_account(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        Ok(DriverAccountProbe {
            signed_in: true,
            account_label: Some("slow@example.com".to_owned()),
            plan_tier: Some("pro".to_owned()),
            credential_owner: AiHarnessCredentialOwner::HarnessProfileDir,
            credential_fingerprint: Some("a".repeat(64)),
        })
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn submit_auth_callback(
        &self,
        _config: &AiHarnessInstanceConfig,
        _submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn submit_auth_credentials(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn sign_out(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        Ok(())
    }

    async fn probe_quota(
        &self,
        config: &AiHarnessInstanceConfig,
        account: &DriverAccountProbe,
        checked_at: i64,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        self.probe_started.notify_one();
        self.probe_release.notified().await;
        Ok(AiHarnessQuotaSnapshot {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            checked_at,
            credential_fingerprint: account.credential_fingerprint.clone(),
            needs_usage_access: false,
            zero_spend_cap: false,
            unavailable: None,
            reset_credits: None,
            windows: vec![
                AiQuotaWindow::new(
                    "session_5h",
                    AiQuotaWindowKind::Session,
                    "5h Session",
                    None,
                    35.0,
                    Some(2_000_000),
                    Some(300),
                )
                .unwrap(),
            ],
        })
    }
}

/// S4 regression test: revoking usage consent mid-probe must never repopulate
/// the cached quota snapshot or return quota bars.
#[tokio::test]
async fn mid_probe_consent_revocation_does_not_repopulate_quota_cache() {
    let probe_started = Arc::new(Notify::new());
    let probe_release = Arc::new(Notify::new());

    let mut registry = LocalHarnessDriverRegistry::with_builtin_drivers();
    registry
        .register(Arc::new(SlowQuotaDriver {
            probe_started: Arc::clone(&probe_started),
            probe_release: Arc::clone(&probe_release),
        }))
        .unwrap();

    let host = Arc::new(
        LocalHarnessControlPlaneHost::builder()
            .with_access_policy(Arc::new(AllowAllPolicy))
            .with_driver_registry(registry)
            .with_instance(
                AiHarnessInstanceConfig::new(
                    AiHarnessInstanceId::new("slow-1").unwrap(),
                    AiHarnessDriverKind::new("slow-custom").unwrap(),
                    "Slow Custom",
                )
                .unwrap()
                .with_usage_access(AiHarnessUsageAccess::Allowed),
            )
            .build()
            .expect("build host"),
    );

    let host_clone = Arc::clone(&host);
    let probe_task = tokio::spawn(async move {
        host_clone
            .quota_snapshot(
                &admin_principal(),
                test_scope(),
                AiHarnessInstanceId::new("slow-1").unwrap(),
            )
            .await
    });

    // Wait until the quota probe is mid-flight, then revoke consent.
    probe_started.notified().await;
    let updated_view = host
        .set_usage_access(
            &admin_principal(),
            test_scope(),
            AiHarnessInstanceId::new("slow-1").unwrap(),
            AiHarnessUsageAccess::Denied,
        )
        .await
        .expect("revoke consent");
    assert_eq!(updated_view.usage_access, AiHarnessUsageAccess::Denied);

    // Let the in-flight probe finish and confirm it fails closed without caching bars.
    probe_release.notify_one();
    let result = probe_task.await.expect("join").expect("snapshot");
    assert!(result.needs_usage_access);
    assert!(result.windows.is_empty());
}

/// Verifies in-band quota updates, pooling across isolated instances, and
/// cache invalidation on consent revocation or credential swap.
#[tokio::test]
async fn in_band_quota_updates_pool_cleanly_and_clear_on_revocation_or_credential_change() {
    let dir = tempdir().expect("tempdir");
    let profile_a = dir.path().join("codex-a");
    let profile_b = dir.path().join("codex-b");
    fs::create_dir_all(&profile_a).unwrap();
    fs::create_dir_all(&profile_b).unwrap();
    fs::write(
        profile_a.join("auth.json"),
        r#"{"tokens":{"access_token":"token-a-v1"}}"#,
    )
    .unwrap();
    fs::write(
        profile_b.join("auth.json"),
        r#"{"tokens":{"access_token":"token-b-v1"}}"#,
    )
    .unwrap();

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-a").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex A",
            )
            .unwrap()
            .with_profile_dir(&profile_a)
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-b").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex B",
            )
            .unwrap()
            .with_profile_dir(&profile_b)
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .build()
        .expect("build host");

    let principal = admin_principal();
    let scope = test_scope();

    // Baseline quota_snapshot returns Unsupported with matching credential fingerprint
    let base_a = host
        .quota_snapshot(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
        )
        .await
        .unwrap();
    let base_b = host
        .quota_snapshot(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-b").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        base_a.unavailable,
        Some(AiQuotaUnavailableReason::Unsupported)
    );
    let fp_a = base_a.credential_fingerprint.clone().expect("fp a");
    let fp_b = base_b.credential_fingerprint.clone().expect("fp b");
    assert_eq!(fp_a.len(), 64);
    assert_ne!(fp_a, fp_b);

    // Push real in-band ticks for both instances
    host.apply_in_band_quota_update(AiHarnessQuotaUpdate {
        instance_id: AiHarnessInstanceId::new("codex-a").unwrap(),
        driver_kind: AiHarnessDriverKind::codex(),
        checked_at: 1_700_000_100,
        credential_fingerprint: Some(fp_a),
        needs_usage_access: None,
        zero_spend_cap: None,
        unavailable: AiQuotaPatch::Clear,
        reset_credits: AiQuotaPatch::Unchanged,
        windows: vec![
            AiQuotaWindow::new(
                "session_5h",
                AiQuotaWindowKind::Session,
                "5h Session",
                None,
                60.0,
                Some(2_000_000),
                Some(300),
            )
            .unwrap(),
        ],
        remove_window_ids: Vec::new(),
    })
    .await
    .unwrap();
    host.apply_in_band_quota_update(AiHarnessQuotaUpdate {
        instance_id: AiHarnessInstanceId::new("codex-b").unwrap(),
        driver_kind: AiHarnessDriverKind::codex(),
        checked_at: 1_700_000_100,
        credential_fingerprint: Some(fp_b),
        needs_usage_access: None,
        zero_spend_cap: None,
        unavailable: AiQuotaPatch::Clear,
        reset_credits: AiQuotaPatch::Unchanged,
        windows: vec![
            AiQuotaWindow::new(
                "session_5h",
                AiQuotaWindowKind::Session,
                "5h Session",
                None,
                20.0,
                Some(2_100_000),
                Some(300),
            )
            .unwrap(),
        ],
        remove_window_ids: Vec::new(),
    })
    .await
    .unwrap();

    // Reading snapshots serves valid in-band windows while fingerprint matches
    let snaps = host
        .quota_snapshots(
            &principal,
            scope.clone(),
            Some(AiHarnessDriverKind::codex()),
        )
        .await
        .unwrap();
    let pooled = pool_harness_quotas(AiHarnessDriverKind::codex(), &snaps).unwrap();
    assert_eq!(pooled.contributing_instance_count, 2);
    assert!((pooled.windows[0].pooled_remaining_percent - 60.0).abs() < 1e-6);

    // Changing auth.json externally swaps the fingerprint and clears stale bars immediately
    fs::write(
        profile_a.join("auth.json"),
        r#"{"tokens":{"access_token":"token-a-v2-swapped"}}"#,
    )
    .unwrap();
    let after_swap = host
        .quota_snapshot(
            &principal,
            scope,
            AiHarnessInstanceId::new("codex-a").unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        after_swap.unavailable,
        Some(AiQuotaUnavailableReason::Unsupported)
    );
    assert!(after_swap.windows.is_empty());
}

/// R3-L1 regression test: Grok sign-in detection parses the real
/// `$GROK_HOME/auth.json` `<issuer>::<uuid>` map shape, treats the instance as
/// signed in only when a non-empty credential entry (`key` or `refresh_token`)
/// exists, surfaces a sanitized non-secret `email` account label when
/// available, and never treats emptied or blank-credential files as signed in.
#[tokio::test]
async fn grok_account_status_parses_real_auth_json_shape_and_rejects_emptied_entries() {
    let dir = tempdir().expect("tempdir");

    let valid_home = dir.path().join("grok-valid");
    let refresh_only_home = dir.path().join("grok-refresh-only");
    let emptied_home = dir.path().join("grok-emptied");
    let blank_creds_home = dir.path().join("grok-blank-creds");
    let legacy_flat_home = dir.path().join("grok-legacy-flat");
    let bad_label_home = dir.path().join("grok-bad-label");
    let missing_home = dir.path().join("grok-missing");

    for home in [
        &valid_home,
        &refresh_only_home,
        &emptied_home,
        &blank_creds_home,
        &legacy_flat_home,
        &bad_label_home,
        &missing_home,
    ] {
        fs::create_dir_all(home).unwrap();
    }

    let valid_bytes = br#"{"https://accounts.example::00000000-0000-4000-8000-000000000010":{"auth_mode":"oauth","coding_data_retention_opt_out":false,"coding_data_team":"team-a","create_time":"2026-01-01T00:00:00Z","email":"dev-grok@example.com","expires_at":"2026-12-31T00:00:00Z","first_name":"Dev","key":"dummy-secret-key","last_name":"Grok","oidc_client_id":"dummy-client","oidc_issuer":"https://accounts.example","principal_id":"00000000-0000-4000-8000-000000000010","principal_type":"user","profile_image_asset_id":"","refresh_token":"dummy-secret-refresh","team_id":"team-a","team_zero_data_retention":false,"user_id":"00000000-0000-4000-8000-000000000010"}}"#;
    let refresh_only_bytes = br#"{"https://accounts.example::00000000-0000-4000-8000-000000000011":{"key":"","refresh_token":"dummy-refresh-only","email":"refresh-only@example.com"}}"#;
    let emptied_bytes = br#"{}"#;
    let blank_creds_bytes = br#"{"https://accounts.example::00000000-0000-4000-8000-000000000012":{"key":"   ","refresh_token":"","email":"stale@example.com"}}"#;
    let legacy_flat_bytes = br#"{"api_key":"flat-non-grok-shape"}"#;
    let bad_label_bytes = br#"{"https://accounts.example::00000000-0000-4000-8000-000000000013":{"key":"dummy-key-ok","email":"bad\u0007label@example.com"}}"#;

    fs::write(valid_home.join("auth.json"), valid_bytes).unwrap();
    fs::write(refresh_only_home.join("auth.json"), refresh_only_bytes).unwrap();
    fs::write(emptied_home.join("auth.json"), emptied_bytes).unwrap();
    fs::write(blank_creds_home.join("auth.json"), blank_creds_bytes).unwrap();
    fs::write(legacy_flat_home.join("auth.json"), legacy_flat_bytes).unwrap();
    fs::write(bad_label_home.join("auth.json"), bad_label_bytes).unwrap();

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-valid").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Valid",
            )
            .unwrap()
            .with_profile_dir(&valid_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-refresh").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Refresh Only",
            )
            .unwrap()
            .with_profile_dir(&refresh_only_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-emptied").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Emptied",
            )
            .unwrap()
            .with_profile_dir(&emptied_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-blank").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Blank",
            )
            .unwrap()
            .with_profile_dir(&blank_creds_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-legacy").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Legacy",
            )
            .unwrap()
            .with_profile_dir(&legacy_flat_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-bad-label").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Bad Label",
            )
            .unwrap()
            .with_profile_dir(&bad_label_home),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-missing").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Missing",
            )
            .unwrap()
            .with_profile_dir(&missing_home),
        )
        .build()
        .expect("build host");

    let principal = admin_principal();
    let scope = test_scope();

    let valid = host
        .account_status(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("grok-valid").unwrap(),
        )
        .await
        .expect("valid status");
    assert!(valid.signed_in);
    assert_eq!(valid.account_label.as_deref(), Some("dev-grok@example.com"));
    assert_eq!(
        valid.credential_owner,
        AiHarnessCredentialOwner::HarnessProfileDir
    );
    let debug_view = format!("{valid:?}");
    assert!(!debug_view.contains("dummy-secret-key"));
    assert!(!debug_view.contains("dummy-secret-refresh"));

    let refresh = host
        .account_status(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("grok-refresh").unwrap(),
        )
        .await
        .expect("refresh-only status");
    assert!(refresh.signed_in);
    assert_eq!(
        refresh.account_label.as_deref(),
        Some("refresh-only@example.com")
    );
    assert_eq!(
        refresh.credential_owner,
        AiHarnessCredentialOwner::HarnessProfileDir
    );

    for signed_out_id in ["grok-emptied", "grok-blank", "grok-legacy", "grok-missing"] {
        let status = host
            .account_status(
                &principal,
                scope.clone(),
                AiHarnessInstanceId::new(signed_out_id).unwrap(),
            )
            .await
            .expect("signed-out status");
        assert!(
            !status.signed_in,
            "{signed_out_id} must report signed_in = false"
        );
        assert_eq!(
            status.account_label, None,
            "{signed_out_id} must not surface an account label when signed out"
        );
        assert_eq!(
            status.credential_owner,
            AiHarnessCredentialOwner::None,
            "{signed_out_id} must report credential_owner = None"
        );
    }

    let bad_label = host
        .account_status(
            &principal,
            scope,
            AiHarnessInstanceId::new("grok-bad-label").unwrap(),
        )
        .await
        .expect("bad-label status");
    assert!(bad_label.signed_in);
    assert_eq!(bad_label.account_label, None);

    // Every auth.json file remains byte-for-byte untouched.
    assert_eq!(fs::read(valid_home.join("auth.json")).unwrap(), valid_bytes);
    assert_eq!(
        fs::read(emptied_home.join("auth.json")).unwrap(),
        emptied_bytes
    );
}

/// R2-N3 regression test: Mise updater runs receive an explicit minimal `PATH`
/// (never inheriting host `PATH`, `HOME`, or `profile_env_key`), while native
/// updaters continue to run without `PATH`, `HOME`, or `profile_env_key`.
#[tokio::test]
async fn mise_updater_receives_explicit_minimal_path_without_home_or_profile_env() {
    let dir = tempdir().expect("tempdir");
    let updater_dir = dir.path().join("bin");
    fs::create_dir_all(&updater_dir).unwrap();
    let mise_bin = updater_dir.join("mise");
    write_fake_elf_binary(&mise_bin, b"mise-binary");

    let mise_install_dir = dir
        .path()
        .join("mise")
        .join("installs")
        .join("npm-openai-codex")
        .join("0.174.0")
        .join("bin");
    fs::create_dir_all(&mise_install_dir).unwrap();
    let codex_bin = mise_install_dir.join("codex");
    write_fake_elf_binary(&codex_bin, b"codex-v1");

    let codex_home = dir.path().join("codex-home");
    fs::create_dir_all(&codex_home).unwrap();

    let updated_payload = {
        let mut bytes = vec![0x7F, b'E', b'L', b'F'];
        bytes.extend_from_slice(b"codex-v2-mise");
        bytes
    };

    let mut runner = RecordingRunner::new(vec!["0.174.0", "0.175.0"]);
    runner.update_writes_bytes = Some((codex_bin.clone(), updated_payload));
    let runner = Arc::new(runner);

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_command_runner(runner.clone())
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-mise").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Mise",
            )
            .unwrap()
            .with_executable_path(&codex_bin)
            .with_updater_executable_path(&mise_bin)
            .with_profile_dir(&codex_home)
            .with_auto_update(true),
        )
        .build()
        .expect("build host");

    let outcome = host
        .apply_update(
            &admin_principal(),
            test_scope(),
            AiHarnessInstanceId::new("codex-mise").unwrap(),
        )
        .await
        .expect("mise update succeeds");
    assert_eq!(outcome.install_origin, AiHarnessInstallOrigin::Mise);
    assert_eq!(outcome.observed_version, "0.175.0");

    let calls = runner.calls.lock().await;
    let update_call = calls
        .iter()
        .find(|c| c.executable == mise_bin && c.args == vec!["upgrade", "npm:@openai/codex"])
        .expect("mise upgrade call recorded");
    #[cfg(unix)]
    assert_eq!(
        update_call.env.get("PATH").map(String::as_str),
        Some("/usr/local/bin:/usr/bin:/bin"),
        "mise updater must receive an explicit minimal PATH"
    );
    #[cfg(not(unix))]
    assert!(
        update_call
            .env
            .get("PATH")
            .is_some_and(|path| !path.is_empty()),
        "mise updater must receive an explicit minimal PATH"
    );
    assert_eq!(
        update_call.env.get("NO_COLOR").map(String::as_str),
        Some("1")
    );
    assert_eq!(update_call.env.get("CI").map(String::as_str), Some("1"));
    assert!(!update_call.env.contains_key("CODEX_HOME"));
    assert!(!update_call.env.contains_key("HOME"));
}

#[derive(Clone, Debug)]
enum SelectiveProbeBehavior {
    Healthy { version: String, signed_in: bool },
    FailDiscovery,
    FailAccount,
    InvalidObservedVersion,
}

struct SelectiveProbeDriver {
    behaviors: BTreeMap<String, SelectiveProbeBehavior>,
    discovery_probes: Arc<Mutex<Vec<String>>>,
    account_probes: Arc<Mutex<Vec<String>>>,
}

impl SelectiveProbeDriver {
    fn new(behaviors: BTreeMap<String, SelectiveProbeBehavior>) -> Self {
        Self {
            behaviors,
            discovery_probes: Arc::new(Mutex::new(Vec::new())),
            account_probes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    async fn take_probes(&self) -> (Vec<String>, Vec<String>) {
        let discovery = std::mem::take(&mut *self.discovery_probes.lock().await);
        let account = std::mem::take(&mut *self.account_probes.lock().await);
        (discovery, account)
    }
}

#[async_trait]
impl LocalHarnessDriver for SelectiveProbeDriver {
    fn driver_kind(&self) -> AiHarnessDriverKind {
        AiHarnessDriverKind::new("selective-probe").unwrap()
    }

    fn default_binary_name(&self) -> &'static str {
        "selective-probe"
    }

    fn profile_env_key(&self) -> &'static str {
        "SELECTIVE_PROBE_HOME"
    }

    fn reviewed_commands(&self) -> ReviewedCliCommands {
        ReviewedCliCommands {
            verified_cli_version: "probe-1.0.0",
            version: &["--version"],
            native_update: None,
            auth_status: None,
            logout: None,
        }
    }

    async fn probe_discovery(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverDiscoveryProbe, AiError> {
        let id = config.instance_id.as_str().to_owned();
        self.discovery_probes.lock().await.push(id.clone());
        match self.behaviors.get(&id) {
            Some(SelectiveProbeBehavior::Healthy { version, .. }) => Ok(DriverDiscoveryProbe {
                installed: true,
                observed_version: Some(version.clone()),
                install_origin: AiHarnessInstallOrigin::Unknown,
                capabilities: AiHarnessCapabilitiesView {
                    supports_account_status: true,
                    ..Default::default()
                },
            }),
            Some(SelectiveProbeBehavior::FailDiscovery) => Err(AiError::ProviderFailed),
            Some(SelectiveProbeBehavior::FailAccount) => Ok(DriverDiscoveryProbe {
                installed: true,
                observed_version: Some("1.0.0".to_owned()),
                install_origin: AiHarnessInstallOrigin::Unknown,
                capabilities: AiHarnessCapabilitiesView {
                    supports_account_status: true,
                    ..Default::default()
                },
            }),
            Some(SelectiveProbeBehavior::InvalidObservedVersion) => Ok(DriverDiscoveryProbe {
                installed: true,
                observed_version: Some("bad\x00version".to_owned()),
                install_origin: AiHarnessInstallOrigin::Unknown,
                capabilities: AiHarnessCapabilitiesView {
                    supports_account_status: false,
                    ..Default::default()
                },
            }),
            None => Err(AiError::NotFound),
        }
    }

    async fn list_models(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        Ok(Vec::new())
    }

    fn build_update_plan(
        &self,
        _config: &AiHarnessInstanceConfig,
        _install_origin: AiHarnessInstallOrigin,
    ) -> Result<Option<AiHarnessUpdateArgvPlan>, AiError> {
        Ok(None)
    }

    fn manual_update_command(&self, _install_origin: AiHarnessInstallOrigin) -> String {
        "manual".to_owned()
    }

    async fn probe_account(
        &self,
        config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAccountProbe, AiError> {
        let id = config.instance_id.as_str().to_owned();
        self.account_probes.lock().await.push(id.clone());
        match self.behaviors.get(&id) {
            Some(SelectiveProbeBehavior::Healthy { signed_in, .. }) => Ok(DriverAccountProbe {
                signed_in: *signed_in,
                account_label: None,
                plan_tier: None,
                credential_owner: AiHarnessCredentialOwner::None,
                credential_fingerprint: None,
            }),
            Some(SelectiveProbeBehavior::InvalidObservedVersion) => Ok(DriverAccountProbe {
                signed_in: false,
                account_label: None,
                plan_tier: None,
                credential_owner: AiHarnessCredentialOwner::None,
                credential_fingerprint: None,
            }),
            Some(SelectiveProbeBehavior::FailAccount) => Err(AiError::ProviderFailed),
            _ => Err(AiError::ProviderFailed),
        }
    }

    async fn start_auth_flow(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn submit_auth_callback(
        &self,
        _config: &AiHarnessInstanceConfig,
        _submission: &AiHarnessAuthCallbackSubmission,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn submit_auth_credentials(
        &self,
        _config: &AiHarnessInstanceConfig,
        _flow_id: &str,
        _entries: &[AiHarnessAuthCredentialEntry],
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<DriverAuthStepResult, AiError> {
        Err(AiError::InvalidConfiguration("unsupported".to_owned()))
    }

    async fn sign_out(
        &self,
        _config: &AiHarnessInstanceConfig,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<(), AiError> {
        Ok(())
    }

    async fn probe_quota(
        &self,
        config: &AiHarnessInstanceConfig,
        account: &DriverAccountProbe,
        checked_at: i64,
        _runner: &dyn AiHarnessCommandRunner,
        _limits: &AiHarnessCommandLimits,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        Ok(AiHarnessQuotaSnapshot {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            checked_at,
            credential_fingerprint: account.credential_fingerprint.clone(),
            needs_usage_access: false,
            zero_spend_cap: false,
            unavailable: Some(AiQuotaUnavailableReason::Unsupported),
            reset_credits: None,
            windows: Vec::new(),
        })
    }
}

struct DenySingleInstancePolicy {
    denied_instance: String,
}

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for DenySingleInstancePolicy {
    async fn can_access_harness(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        instance_id: Option<&AiHarnessInstanceId>,
        _action: AiHarnessControlPlaneAction,
    ) -> bool {
        !matches!(instance_id, Some(id) if id.as_str() == self.denied_instance)
    }
}

/// Regression test for #1137: `LocalHarnessControlPlaneHost::resolve_harnesses`
/// probes only the requested `instance_ids` so unrelated broken probes do not
/// block discovery or consented usage ingestion, while broken requested
/// instances still fail closed, disabled instances preserve disabled discovery
/// semantics, duplicate/unsorted IDs are deduplicated in deterministic sorted
/// order, and unknown/empty requests behave cleanly without probing.
#[tokio::test]
async fn resolve_harnesses_skips_unrelated_broken_probes_and_preserves_fail_closed_invariants() {
    let mut behaviors = BTreeMap::new();
    behaviors.insert(
        "alpha-healthy".to_owned(),
        SelectiveProbeBehavior::Healthy {
            version: "1.0.0".to_owned(),
            signed_in: true,
        },
    );
    behaviors.insert(
        "zeta-healthy".to_owned(),
        SelectiveProbeBehavior::Healthy {
            version: "2.0.0".to_owned(),
            signed_in: false,
        },
    );
    behaviors.insert(
        "broken-discovery".to_owned(),
        SelectiveProbeBehavior::FailDiscovery,
    );
    behaviors.insert(
        "broken-account".to_owned(),
        SelectiveProbeBehavior::FailAccount,
    );
    behaviors.insert(
        "broken-view".to_owned(),
        SelectiveProbeBehavior::InvalidObservedVersion,
    );
    behaviors.insert(
        "disabled-harness".to_owned(),
        SelectiveProbeBehavior::FailAccount,
    );

    let driver = Arc::new(SelectiveProbeDriver::new(behaviors));
    let mut registry = LocalHarnessDriverRegistry::new();
    registry.register(driver.clone()).unwrap();

    let kind = AiHarnessDriverKind::new("selective-probe").unwrap();
    let alpha_id = AiHarnessInstanceId::new("alpha-healthy").unwrap();
    let zeta_id = AiHarnessInstanceId::new("zeta-healthy").unwrap();
    let broken_discovery_id = AiHarnessInstanceId::new("broken-discovery").unwrap();
    let broken_account_id = AiHarnessInstanceId::new("broken-account").unwrap();
    let broken_view_id = AiHarnessInstanceId::new("broken-view").unwrap();
    let disabled_id = AiHarnessInstanceId::new("disabled-harness").unwrap();
    let unknown_id = AiHarnessInstanceId::new("unknown-harness").unwrap();

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_driver_registry(registry)
        .with_command_runner(Arc::new(RecordingRunner::new(vec![])))
        .with_instance(
            AiHarnessInstanceConfig::new(alpha_id.clone(), kind.clone(), "Alpha Healthy")
                .unwrap()
                .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(zeta_id.clone(), kind.clone(), "Zeta Healthy")
                .unwrap()
                .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                broken_discovery_id.clone(),
                kind.clone(),
                "Broken Discovery",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(broken_account_id.clone(), kind.clone(), "Broken Account")
                .unwrap()
                .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(broken_view_id.clone(), kind.clone(), "Broken View")
                .unwrap()
                .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(disabled_id.clone(), kind, "Disabled Harness")
                .unwrap()
                .with_enabled(false)
                .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .build()
        .expect("build host");

    let principal = admin_principal();
    let scope = test_scope();

    // Full discovery (`list_harnesses`) still fails closed because broken
    // harnesses are configured on the host.
    let list_err = host
        .list_harnesses(&principal, scope.clone())
        .await
        .expect_err("list_harnesses must still fail closed on broken configured harness");
    assert!(matches!(list_err, AiError::ProviderFailed));
    let _ = driver.take_probes().await;

    // (a) Unrelated broken harnesses MUST NOT block `resolve_harnesses` for a
    // healthy requested instance, and unrelated harnesses MUST NOT be probed.
    let resolved = host
        .resolve_harnesses(&principal, scope.clone(), std::slice::from_ref(&alpha_id))
        .await
        .expect("unrelated broken harnesses must not block resolving a healthy instance");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].instance_id, "alpha-healthy");
    assert_eq!(resolved[0].observed_version.as_deref(), Some("1.0.0"));
    assert_eq!(resolved[0].readiness, AiHarnessReadiness::Ready);
    assert!(resolved[0].enabled);
    assert_eq!(resolved[0].usage_access, AiHarnessUsageAccess::Allowed);
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert_eq!(discovery_probes, vec!["alpha-healthy".to_owned()]);
    assert_eq!(account_probes, vec!["alpha-healthy".to_owned()]);

    // (b) Broken requested harnesses MUST still fail closed across discovery
    // failure, account probe failure, and view validation failure.
    let err = host
        .resolve_harnesses(
            &principal,
            scope.clone(),
            std::slice::from_ref(&broken_discovery_id),
        )
        .await
        .expect_err("broken discovery probe on requested instance must fail closed");
    assert!(matches!(err, AiError::ProviderFailed));
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert_eq!(discovery_probes, vec!["broken-discovery".to_owned()]);
    assert!(account_probes.is_empty());

    let err = host
        .resolve_harnesses(
            &principal,
            scope.clone(),
            &[alpha_id.clone(), broken_discovery_id.clone()],
        )
        .await
        .expect_err("mixed batch containing broken requested instance must fail closed");
    assert!(matches!(err, AiError::ProviderFailed));
    let _ = driver.take_probes().await;

    let err = host
        .resolve_harnesses(
            &principal,
            scope.clone(),
            std::slice::from_ref(&broken_account_id),
        )
        .await
        .expect_err("broken account probe on requested instance must fail closed");
    assert!(matches!(err, AiError::ProviderFailed));
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert_eq!(discovery_probes, vec!["broken-account".to_owned()]);
    assert_eq!(account_probes, vec!["broken-account".to_owned()]);

    let err = host
        .resolve_harnesses(
            &principal,
            scope.clone(),
            std::slice::from_ref(&broken_view_id),
        )
        .await
        .expect_err("invalid discovery view on requested instance must fail closed");
    assert!(matches!(err, AiError::InvalidInput(_)));
    let _ = driver.take_probes().await;

    // Disabled requested instance matches `build_discovery_view` / `list_harnesses`:
    // reports `enabled = false`, `readiness = Disabled`, and skips account probing.
    let disabled_views = host
        .resolve_harnesses(
            &principal,
            scope.clone(),
            std::slice::from_ref(&disabled_id),
        )
        .await
        .expect("disabled requested instance resolves with disabled view");
    assert_eq!(disabled_views.len(), 1);
    assert_eq!(disabled_views[0].instance_id, "disabled-harness");
    assert!(!disabled_views[0].enabled);
    assert_eq!(disabled_views[0].readiness, AiHarnessReadiness::Disabled);
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert_eq!(discovery_probes, vec!["disabled-harness".to_owned()]);
    assert!(
        account_probes.is_empty(),
        "disabled instance must skip account probing just like list_harnesses"
    );

    // (c) Duplicate and unsorted requested IDs are deduplicated, probed once
    // each, and returned in deterministic lexicographic order matching `list_harnesses`.
    let deduped = host
        .resolve_harnesses(
            &principal,
            scope.clone(),
            &[
                zeta_id.clone(),
                alpha_id.clone(),
                zeta_id.clone(),
                alpha_id.clone(),
            ],
        )
        .await
        .expect("duplicate requested IDs resolve cleanly once each");
    let ids: Vec<&str> = deduped
        .iter()
        .map(|view| view.instance_id.as_str())
        .collect();
    assert_eq!(ids, vec!["alpha-healthy", "zeta-healthy"]);
    assert_eq!(deduped[0].readiness, AiHarnessReadiness::Ready);
    assert_eq!(deduped[1].readiness, AiHarnessReadiness::AuthRequired);
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert_eq!(
        discovery_probes,
        vec!["alpha-healthy".to_owned(), "zeta-healthy".to_owned()]
    );
    assert_eq!(
        account_probes,
        vec!["alpha-healthy".to_owned(), "zeta-healthy".to_owned()]
    );

    // Unknown requested IDs return empty (matching default `resolve_harnesses` /
    // `list_harnesses` filtering so ingestion fails closed with `Forbidden`
    // without leaking existence) and trigger zero probes.
    let unknown_only = host
        .resolve_harnesses(&principal, scope.clone(), std::slice::from_ref(&unknown_id))
        .await
        .expect("unknown requested ID omits entry without probing");
    assert!(unknown_only.is_empty());
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert!(discovery_probes.is_empty());
    assert!(account_probes.is_empty());

    let healthy_and_unknown = host
        .resolve_harnesses(&principal, scope.clone(), &[alpha_id, unknown_id])
        .await
        .expect("mixed healthy and unknown IDs resolve only healthy");
    assert_eq!(healthy_and_unknown.len(), 1);
    assert_eq!(healthy_and_unknown[0].instance_id, "alpha-healthy");
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert_eq!(discovery_probes, vec!["alpha-healthy".to_owned()]);
    assert_eq!(account_probes, vec!["alpha-healthy".to_owned()]);

    // Empty `instance_ids` returns empty immediately without probing anything.
    let empty = host
        .resolve_harnesses(&principal, scope, &[])
        .await
        .expect("empty instance_ids resolves cleanly");
    assert!(empty.is_empty());
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert!(discovery_probes.is_empty());
    assert!(account_probes.is_empty());
}

/// Regression test for #1137: `resolve_harnesses` enforces default-deny scope
/// authorization (even on empty `instance_ids`) and per-instance authorization
/// before probing so policy-denied broken instances never leak probe errors.
#[tokio::test]
async fn resolve_harnesses_enforces_policy_even_on_empty_or_denied_broken_instances() {
    let mut behaviors = BTreeMap::new();
    behaviors.insert(
        "public-healthy".to_owned(),
        SelectiveProbeBehavior::Healthy {
            version: "1.0.0".to_owned(),
            signed_in: true,
        },
    );
    behaviors.insert(
        "private-broken".to_owned(),
        SelectiveProbeBehavior::FailDiscovery,
    );

    let driver = Arc::new(SelectiveProbeDriver::new(behaviors));
    let mut registry = LocalHarnessDriverRegistry::new();
    registry.register(driver.clone()).unwrap();

    let kind = AiHarnessDriverKind::new("selective-probe").unwrap();
    let public_id = AiHarnessInstanceId::new("public-healthy").unwrap();
    let private_broken_id = AiHarnessInstanceId::new("private-broken").unwrap();

    // 1. Default-deny policy refuses both non-empty and empty `instance_ids`.
    let deny_all_host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(DenyAllAiHarnessControlPlaneAccessPolicy))
        .with_driver_registry(registry)
        .with_command_runner(Arc::new(RecordingRunner::new(vec![])))
        .with_instance(
            AiHarnessInstanceConfig::new(public_id.clone(), kind.clone(), "Public Healthy")
                .unwrap(),
        )
        .build()
        .expect("build deny-all host");

    let principal = admin_principal();
    let scope = test_scope();

    let err = deny_all_host
        .resolve_harnesses(&principal, scope.clone(), std::slice::from_ref(&public_id))
        .await
        .expect_err("DenyAll policy must refuse resolve_harnesses");
    assert!(matches!(err, AiError::Forbidden));

    let err = deny_all_host
        .resolve_harnesses(&principal, scope.clone(), &[])
        .await
        .expect_err("DenyAll policy must refuse resolve_harnesses even for empty instance_ids");
    assert!(matches!(err, AiError::Forbidden));
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert!(discovery_probes.is_empty());
    assert!(account_probes.is_empty());

    // 2. Per-instance policy omits `private-broken` without probing it.
    let mut registry = LocalHarnessDriverRegistry::new();
    registry.register(driver.clone()).unwrap();
    let scoped_host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(DenySingleInstancePolicy {
            denied_instance: "private-broken".to_owned(),
        }))
        .with_driver_registry(registry)
        .with_command_runner(Arc::new(RecordingRunner::new(vec![])))
        .with_instance(
            AiHarnessInstanceConfig::new(public_id.clone(), kind.clone(), "Public Healthy")
                .unwrap(),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(private_broken_id.clone(), kind, "Private Broken")
                .unwrap(),
        )
        .build()
        .expect("build scoped host");

    let denied_only = scoped_host
        .resolve_harnesses(
            &principal,
            scope.clone(),
            std::slice::from_ref(&private_broken_id),
        )
        .await
        .expect("policy-denied broken instance must be omitted rather than probed");
    assert!(denied_only.is_empty());
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert!(discovery_probes.is_empty());
    assert!(account_probes.is_empty());

    let mixed = scoped_host
        .resolve_harnesses(&principal, scope, &[public_id, private_broken_id])
        .await
        .expect("policy-denied broken instance must not block permitted healthy instance");
    assert_eq!(mixed.len(), 1);
    assert_eq!(mixed[0].instance_id, "public-healthy");
    let (discovery_probes, account_probes) = driver.take_probes().await;
    assert_eq!(discovery_probes, vec!["public-healthy".to_owned()]);
    assert_eq!(account_probes, vec!["public-healthy".to_owned()]);
}

#[tokio::test]
async fn antigravity_control_plane_enforces_single_instance_no_aliases_no_overrides_no_probing_or_quota()
 {
    let dir = tempdir().expect("tempdir");
    let profile = dir.path().join("agy-profile");
    let root = dir.path().join("agy-transcripts");
    fs::create_dir_all(&profile).unwrap();
    fs::create_dir_all(&root).unwrap();

    let base_agy = || {
        AiHarnessInstanceConfig::new(
            AiHarnessInstanceId::new("agy-single").unwrap(),
            AiHarnessDriverKind::antigravity(),
            "Antigravity Single",
        )
        .unwrap()
    };

    // 1. config.validate rejects profile_dir, shared/host credentials, updater,
    //    transcript_root, custom env allowlist, auto_update, and Allowed usage access.
    assert!(base_agy().with_profile_dir(&profile).validate().is_err());
    assert!(
        base_agy()
            .with_credential_owner(AiHarnessCredentialOwner::OsKeychain)
            .validate()
            .is_err()
    );
    assert!(
        base_agy()
            .with_updater_executable_path(dir.path().join("mise"))
            .validate()
            .is_err()
    );
    assert!(
        base_agy()
            .with_transcript_root(&root, "owner-1")
            .validate()
            .is_err()
    );
    assert!(
        base_agy()
            .with_environment_allowlist(["LANG"])
            .unwrap()
            .validate()
            .is_err()
    );
    assert!(base_agy().with_auto_update(true).validate().is_err());
    assert!(
        base_agy()
            .with_usage_access(AiHarnessUsageAccess::Allowed)
            .validate()
            .is_err()
    );

    // 2. Non-Antigravity drivers cannot alias reserved Antigravity executables or env vars.
    for alias in [
        "/opt/bin/antigravity",
        "/opt/bin/antigravity-acp",
        "/opt/bin/agy",
        "/opt/bin/AGY.EXE",
    ] {
        let cfg = AiHarnessInstanceConfig::new(
            AiHarnessInstanceId::new("codex-alias").unwrap(),
            AiHarnessDriverKind::codex(),
            "Codex Alias",
        )
        .unwrap()
        .with_executable_path(alias);
        assert!(
            cfg.validate().is_err(),
            "non-antigravity executable alias `{alias}` must be rejected"
        );
    }
    let env_alias = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("codex-env-alias").unwrap(),
        AiHarnessDriverKind::codex(),
        "Codex Env Alias",
    )
    .unwrap()
    .with_environment_allowlist(["ANTIGRAVITY_HOME"])
    .unwrap();
    assert!(env_alias.validate().is_err());

    // 3. Custom driver override for reserved `antigravity` kind is rejected.
    let mut custom_registry = LocalHarnessDriverRegistry::new();
    assert!(
        custom_registry
            .register(Arc::new(AntigravityHarnessDriver::new()))
            .is_err()
    );

    // 4. Multiple Antigravity instances (even with distinct IDs) are rejected by builder.
    let second_agy = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("agy-second").unwrap(),
        AiHarnessDriverKind::antigravity(),
        "Antigravity Second",
    )
    .unwrap();
    let multi_err = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_instance(base_agy())
        .with_instance(second_agy)
        .build();
    assert!(matches!(multi_err, Err(AiError::InvalidConfiguration(_))));

    // 5. Single valid Antigravity instance alongside Codex:
    //    - ZERO subprocess calls on discovery, check_update, quota, account, sign_out
    //    - Mixed quota_snapshots excludes Antigravity while returning Codex
    //    - set_usage_access(Allowed), apply_in_band_quota_update, apply_update, and
    //      (when compiled) scan_instance_transcripts all fail closed!
    let spy = Arc::new(RecordingRunner::new(vec!["antigravity-acp 1.0.0"]));
    let fake_bin = dir.path().join("antigravity-acp");
    write_fake_elf_binary(&fake_bin, b"agy");
    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_command_runner(spy.clone())
        .with_instance(base_agy().with_executable_path(&fake_bin))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-mix").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Mix",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .build()
        .expect("single antigravity + codex host should build");

    let principal = admin_principal();
    let scope = test_scope();
    let agy_id = AiHarnessInstanceId::new("agy-single").unwrap();

    // Discovery returns installed = false and all capabilities disabled with ZERO subprocess calls.
    let list = host
        .list_harnesses(&principal, scope.clone())
        .await
        .expect("list");
    let agy_view = list
        .iter()
        .find(|v| v.instance_id == "agy-single")
        .expect("agy view");
    assert!(!agy_view.installed);
    assert_eq!(agy_view.observed_version, None);
    assert!(!agy_view.capabilities.supports_local_execution);
    assert!(!agy_view.capabilities.supports_update_check);
    assert!(!agy_view.capabilities.supports_auto_update);
    assert!(!agy_view.capabilities.supports_quota_probe);
    assert!(!agy_view.capabilities.supports_account_status);
    assert!(
        spy.calls.lock().await.is_empty(),
        "unverified antigravity discovery must invoke ZERO subprocesses"
    );

    // Enabling usage access is blocked.
    assert!(matches!(
        host.set_usage_access(
            &principal,
            scope.clone(),
            agy_id.clone(),
            AiHarnessUsageAccess::Allowed,
        )
        .await,
        Err(AiError::InvalidConfiguration(_))
    ));

    // In-band quota update is blocked.
    assert!(matches!(
        host.apply_in_band_quota_update(graphql_orm_ai::AiHarnessQuotaUpdate {
            instance_id: agy_id.clone(),
            driver_kind: AiHarnessDriverKind::antigravity(),
            checked_at: 1_700_000_000,
            credential_fingerprint: None,
            needs_usage_access: Some(false),
            zero_spend_cap: None,
            unavailable: graphql_orm_ai::AiQuotaPatch::Clear,
            reset_credits: graphql_orm_ai::AiQuotaPatch::Unchanged,
            windows: Vec::new(),
            remove_window_ids: Vec::new(),
        })
        .await,
        Err(AiError::InvalidConfiguration(_))
    ));

    // Single and filtered quota reads fail closed; mixed list excludes Antigravity.
    assert!(matches!(
        host.quota_snapshot(&principal, scope.clone(), agy_id.clone())
            .await,
        Err(AiError::InvalidConfiguration(_))
    ));
    assert!(matches!(
        host.quota_snapshots(
            &principal,
            scope.clone(),
            Some(AiHarnessDriverKind::antigravity())
        )
        .await,
        Err(AiError::InvalidConfiguration(_))
    ));
    let mixed_quotas = host
        .quota_snapshots(&principal, scope.clone(), None)
        .await
        .expect("mixed quota list");
    assert_eq!(mixed_quotas.len(), 1);
    assert_eq!(mixed_quotas[0].driver_kind, AiHarnessDriverKind::CODEX);

    // Auto-update, sign-out, account status all fail closed with ZERO runner calls.
    assert!(
        host.apply_update(&principal, scope.clone(), agy_id.clone())
            .await
            .is_err()
    );
    assert!(
        host.sign_out(&principal, scope.clone(), agy_id.clone())
            .await
            .is_err()
    );
    assert!(
        host.account_status(&principal, scope.clone(), agy_id.clone())
            .await
            .is_err()
    );

    #[cfg(feature = "local-transcript-scan")]
    {
        assert!(matches!(
            host.scan_instance_transcripts(
                &principal,
                scope.clone(),
                agy_id.clone(),
                &std::collections::BTreeSet::new(),
                &graphql_orm_ai_harnesses::TranscriptScanLimits::default(),
            )
            .await,
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    assert!(
        spy.calls.lock().await.is_empty(),
        "antigravity control-plane paths must invoke ZERO subprocesses"
    );

    // 6. Reserved custom driver kind aliases (`agy`, `antigravity_acp`,
    //    `antigravity-acp`) are refused in both `LocalHarnessDriverRegistry::register`
    //    and `AiHarnessInstanceConfig::validate`.
    struct AliasDriver(AiHarnessDriverKind);

    #[async_trait::async_trait]
    impl LocalHarnessDriver for AliasDriver {
        fn driver_kind(&self) -> AiHarnessDriverKind {
            self.0.clone()
        }
        fn default_binary_name(&self) -> &'static str {
            "custom"
        }
        fn profile_env_key(&self) -> &'static str {
            "CUSTOM_HOME"
        }
        fn reviewed_commands(&self) -> ReviewedCliCommands {
            ReviewedCliCommands {
                verified_cli_version: "unverified",
                version: &[],
                native_update: None,
                auth_status: None,
                logout: None,
            }
        }
        async fn probe_discovery(
            &self,
            _config: &AiHarnessInstanceConfig,
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<DriverDiscoveryProbe, AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
        async fn list_models(
            &self,
            _config: &AiHarnessInstanceConfig,
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<Vec<graphql_orm_ai::AiHarnessModelCatalogEntry>, AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
        fn build_update_plan(
            &self,
            _config: &AiHarnessInstanceConfig,
            _install_origin: AiHarnessInstallOrigin,
        ) -> Result<Option<graphql_orm_ai::AiHarnessUpdateArgvPlan>, AiError> {
            Ok(None)
        }
        fn manual_update_command(&self, _install_origin: AiHarnessInstallOrigin) -> String {
            String::new()
        }
        async fn probe_account(
            &self,
            _config: &AiHarnessInstanceConfig,
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<DriverAccountProbe, AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
        async fn start_auth_flow(
            &self,
            _config: &AiHarnessInstanceConfig,
            _flow_id: &str,
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<DriverAuthStepResult, AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
        async fn submit_auth_callback(
            &self,
            _config: &AiHarnessInstanceConfig,
            _submission: &graphql_orm_ai::AiHarnessAuthCallbackSubmission,
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<DriverAuthStepResult, AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
        async fn submit_auth_credentials(
            &self,
            _config: &AiHarnessInstanceConfig,
            _flow_id: &str,
            _entries: &[graphql_orm_ai::AiHarnessAuthCredentialEntry],
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<DriverAuthStepResult, AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
        async fn sign_out(
            &self,
            _config: &AiHarnessInstanceConfig,
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<(), AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
        async fn probe_quota(
            &self,
            _config: &AiHarnessInstanceConfig,
            _account: &DriverAccountProbe,
            _checked_at: i64,
            _runner: &dyn AiHarnessCommandRunner,
            _limits: &AiHarnessCommandLimits,
        ) -> Result<graphql_orm_ai::AiHarnessQuotaSnapshot, AiError> {
            Err(AiError::InvalidConfiguration("disabled".to_owned()))
        }
    }

    for alias in ["agy", "antigravity_acp", "antigravity-acp"] {
        let kind = AiHarnessDriverKind::new(alias).expect("valid identifier syntax");
        let mut custom_registry = LocalHarnessDriverRegistry::new();
        assert!(
            matches!(
                custom_registry.register(Arc::new(AliasDriver(kind.clone()))),
                Err(AiError::InvalidConfiguration(_))
            ),
            "reserved alias `{alias}` must be refused in driver registry"
        );
        let cfg = AiHarnessInstanceConfig::new(
            AiHarnessInstanceId::new(format!("alias-{alias}")).unwrap(),
            kind,
            "Reserved Alias",
        )
        .unwrap();
        assert!(
            matches!(cfg.validate(), Err(AiError::InvalidConfiguration(_))),
            "reserved alias `{alias}` must be refused in instance config"
        );
    }
}

/// Regression test (#1239): verifies `CLAUDE_CODE_REVIEWED_COMMANDS` matches
/// `2.1.353 (Claude Code)` and `ClaudeCodeHarnessDriver::probe_account`
/// handles both signed-out and signed-in `claude auth status --json` payloads
/// with extra informational fields (`projectsDirectory`, `configDirectory`,
/// `authMethod`, `apiProvider`, etc.) without leaking local paths.
#[tokio::test]
async fn claude_code_2_1_353_auth_status_json_handles_extra_fields_without_leaking_paths() {
    assert_eq!(
        CLAUDE_CODE_REVIEWED_COMMANDS.verified_cli_version,
        "2.1.353 (Claude Code)"
    );

    let dir = tempdir().expect("tempdir");
    let claude_bin = dir.path().join("claude");
    let profile_dir = dir.path().join("claude-profile");
    fs::create_dir_all(&profile_dir).expect("profile dir");
    write_fake_elf_binary(&claude_bin, b"claude-2.1.353");

    let cfg = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("claude-21353").unwrap(),
        AiHarnessDriverKind::claude_code(),
        "Claude Code",
    )
    .unwrap()
    .with_executable_path(&claude_bin)
    .with_profile_dir(&profile_dir);

    struct FixedAuthStatusRunner(String);

    #[async_trait]
    impl AiHarnessCommandRunner for FixedAuthStatusRunner {
        async fn run(
            &self,
            request: AiHarnessCommandRequest,
        ) -> Result<AiHarnessCommandOutput, AiError> {
            assert_eq!(request.args, ["auth", "status", "--json"]);
            Ok(AiHarnessCommandOutput {
                exit_code: Some(0),
                success: true,
                stdout: self.0.clone(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            })
        }
    }

    let driver = ClaudeCodeHarnessDriver::new();
    let limits = AiHarnessCommandLimits::default();

    // 1. Offline signed-out `2.1.353 (Claude Code)` shape (captured under
    //    network-isolated empty CLAUDE_CONFIG_DIR).
    let signed_out_runner = FixedAuthStatusRunner(
        r#"{"loggedIn":false,"authMethod":"none","apiProvider":"firstParty","analyticsDisabled":false,"projectsDirectory":"/tmp/isolated/projects","configDirectory":"/tmp/isolated","loginExpiresAt":null,"consoleProfileSignInOffered":true}"#
            .to_owned(),
    );
    let signed_out = driver
        .probe_account(&cfg, &signed_out_runner, &limits)
        .await
        .expect("signed-out probe");
    assert!(!signed_out.signed_in);
    assert_eq!(signed_out.account_label, None);
    assert_eq!(signed_out.plan_tier, None);
    assert_eq!(signed_out.credential_fingerprint, None);

    // 2. Signed-in shape carrying extra `2.1.353` fields preserves clean
    //    email/subscriptionType while never leaking local paths.
    let signed_in_runner = FixedAuthStatusRunner(
        r#"{"loggedIn":true,"email":"ops@example.com","subscriptionType":"max","authMethod":"oauth","apiProvider":"firstParty","projectsDirectory":"/tmp/isolated/projects","configDirectory":"/tmp/isolated"}"#
            .to_owned(),
    );
    let signed_in = driver
        .probe_account(&cfg, &signed_in_runner, &limits)
        .await
        .expect("signed-in probe");
    assert!(signed_in.signed_in);
    assert_eq!(signed_in.account_label.as_deref(), Some("ops@example.com"));
    assert_eq!(signed_in.plan_tier.as_deref(), Some("max"));
    assert!(
        !format!("{signed_in:?}").contains("/tmp/isolated"),
        "local config/project directories must never appear in DriverAccountProbe"
    );

    // 3. Control-bearing display labels fail closed to `None`.
    let control_runner = FixedAuthStatusRunner(
        r#"{"loggedIn":true,"email":"ops\u001b[31m@example.com","subscriptionType":"max\u0007"}"#
            .to_owned(),
    );
    let control_probe = driver
        .probe_account(&cfg, &control_runner, &limits)
        .await
        .expect("control-bearing probe");
    assert!(control_probe.signed_in);
    assert_eq!(control_probe.account_label, None);
    assert_eq!(control_probe.plan_tier, None);
}
