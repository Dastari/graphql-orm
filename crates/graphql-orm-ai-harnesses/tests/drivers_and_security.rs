//! Unit and integration tests for local-CLI harness drivers, process security
//! invariants, update verification, quota lifecycle, and credential isolation.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAccountService, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowStatus, AiHarnessAuthInteraction,
    AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction, AiHarnessDiscoveryService,
    AiHarnessDriverKind, AiHarnessInstallOrigin, AiHarnessInstanceId, AiHarnessMaintenanceService,
    AiHarnessModelCatalogService, AiHarnessQuotaService, AiHarnessQuotaUpdate, AiHarnessReadiness,
    AiHarnessUsageAccess, AiProviderOptionRole, AiQuotaPatch, AiQuotaUnavailableReason,
    AiQuotaWindow, AiQuotaWindowKind, AiScope, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES,
    pool_harness_quotas,
};
use graphql_orm_ai_harnesses::{
    AiHarnessCommandLimits, AiHarnessCommandOutput, AiHarnessCommandRequest,
    AiHarnessCommandRunner, AiHarnessInstanceConfig, LocalHarnessControlPlaneHost,
    LocalHarnessDriverRegistry, TokioHarnessCommandRunner, detect_install_origin,
    sanitize_terminal_excerpt, sha256_file_bounded, verify_executable_on_disk,
};
use secrecy::SecretString;
use tempfile::tempdir;
use tokio::sync::Notify;
use uuid::Uuid;

fn admin_principal() -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: "admin-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec!["ai-admin".to_owned()],
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    })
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

struct ScriptedRunner {
    version_counter: AtomicUsize,
    versions: Vec<String>,
    quota_json: tokio::sync::RwLock<Option<String>>,
    update_gate: Option<Arc<Notify>>,
    update_started: Option<Arc<Notify>>,
    update_writes_bytes: Option<(std::path::PathBuf, Vec<u8>)>,
}

impl ScriptedRunner {
    fn new(versions: Vec<&str>) -> Self {
        Self {
            version_counter: AtomicUsize::new(0),
            versions: versions.into_iter().map(str::to_owned).collect(),
            quota_json: tokio::sync::RwLock::new(None),
            update_gate: None,
            update_started: None,
            update_writes_bytes: None,
        }
    }
}

#[async_trait]
impl AiHarnessCommandRunner for ScriptedRunner {
    async fn run(
        &self,
        request: AiHarnessCommandRequest,
    ) -> Result<AiHarnessCommandOutput, AiError> {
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
                stdout: format!("harness {version}\n"),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            });
        }
        if request.args.iter().any(|arg| arg == "--json") {
            let guard = self.quota_json.read().await;
            if let Some(body) = guard.as_deref() {
                return Ok(AiHarnessCommandOutput {
                    exit_code: Some(0),
                    success: true,
                    stdout: body.to_owned(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                });
            }
            return Ok(AiHarnessCommandOutput {
                exit_code: Some(1),
                success: false,
                stdout: String::new(),
                stderr: "upstream temporary failure".to_owned(),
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
    let duplicate =
        registry.register(Arc::new(graphql_orm_ai_harnesses::CodexHarnessDriver::new()));
    assert!(matches!(duplicate, Err(AiError::AlreadyExists(_))));
}

#[test]
fn install_origin_detection_and_executable_disk_verification() {
    let dir = tempdir().expect("tempdir");

    // Fake native ELF binary -> NativeInstaller
    let native_bin = dir.path().join("codex");
    write_fake_elf_binary(&native_bin, b"v1");
    assert_eq!(
        detect_install_origin(&native_bin, None),
        AiHarnessInstallOrigin::NativeInstaller
    );
    assert!(verify_executable_on_disk(&native_bin, true).is_ok());

    // Wrapper script with shebang -> WrapperScript (manual-only)
    let wrapper_bin = dir.path().join("codex-wrapper");
    fs::write(&wrapper_bin, "#!/bin/sh\necho 1.0.0\n").expect("write wrapper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper_bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    assert_eq!(
        detect_install_origin(&wrapper_bin, None),
        AiHarnessInstallOrigin::WrapperScript
    );
    assert!(!detect_install_origin(&wrapper_bin, None).allows_reviewed_auto_update());

    // Override ContainerImmutable -> manual-only
    assert_eq!(
        detect_install_origin(
            &native_bin,
            Some(AiHarnessInstallOrigin::ContainerImmutable)
        ),
        AiHarnessInstallOrigin::ContainerImmutable
    );

    // Path inside node_modules -> Npm
    let npm_dir = dir.path().join("lib").join("node_modules").join("codex");
    fs::create_dir_all(&npm_dir).expect("mkdir npm");
    let npm_bin = npm_dir.join("codex");
    fs::write(&npm_bin, "#!/usr/bin/env node\n").expect("write npm bin");
    assert_eq!(
        detect_install_origin(&npm_bin, None),
        AiHarnessInstallOrigin::Npm
    );

    // Path inside mise/installs -> Mise
    let mise_dir = dir.path().join("mise").join("installs").join("codex");
    fs::create_dir_all(&mise_dir).expect("mkdir mise");
    let mise_bin = mise_dir.join("codex");
    write_fake_elf_binary(&mise_bin, b"mise");
    assert_eq!(
        detect_install_origin(&mise_bin, None),
        AiHarnessInstallOrigin::Mise
    );

    // Missing binary -> Unknown (fail-closed)
    assert_eq!(
        detect_install_origin(&dir.path().join("missing"), None),
        AiHarnessInstallOrigin::Unknown
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};

        // Symlink -> WrapperScript and refused when require_no_symlink = true
        let link_path = dir.path().join("codex-link");
        symlink(&native_bin, &link_path).expect("symlink");
        assert_eq!(
            detect_install_origin(&link_path, None),
            AiHarnessInstallOrigin::WrapperScript
        );
        assert!(verify_executable_on_disk(&link_path, true).is_err());
        assert!(verify_executable_on_disk(&link_path, false).is_ok());

        // World-writable binary -> refused
        let ww_bin = dir.path().join("codex-ww");
        write_fake_elf_binary(&ww_bin, b"ww");
        fs::set_permissions(&ww_bin, fs::Permissions::from_mode(0o777)).expect("chmod 777");
        assert!(verify_executable_on_disk(&ww_bin, true).is_err());

        // Non-executable file -> refused
        let non_exec = dir.path().join("codex-noexec");
        fs::write(&non_exec, b"\x7fELF").expect("write non-exec");
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o600)).expect("chmod 600");
        assert!(verify_executable_on_disk(&non_exec, true).is_err());

        // Executable in world-writable parent dir -> refused
        let ww_dir = dir.path().join("world-writable");
        fs::create_dir_all(&ww_dir).expect("mkdir ww");
        fs::set_permissions(&ww_dir, fs::Permissions::from_mode(0o777)).expect("chmod dir 777");
        let in_ww = ww_dir.join("codex");
        write_fake_elf_binary(&in_ww, b"in-ww");
        assert!(verify_executable_on_disk(&in_ww, true).is_err());
    }
}

#[test]
fn sanitize_terminal_excerpt_strips_ansi_bidi_and_truncates_utf8() {
    let raw = "\x1b[31mError:\x1b[0m \x1b]0;Window Title\x07line1\r\n\tline2\u{202E}rtl\0end";
    let (cleaned, truncated) = sanitize_terminal_excerpt(raw, 1024);
    assert!(!truncated);
    assert_eq!(cleaned, "Error: line1\n\tline2rtlend");

    let huge = "a".repeat(MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES + 200);
    let (tail, was_truncated) =
        sanitize_terminal_excerpt(&huge, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES + 100);
    assert!(was_truncated);
    assert_eq!(tail.len(), MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES);

    let interaction = AiHarnessAuthInteraction::Terminal {
        redacted_output_excerpt: cleaned,
        truncated: false,
    };
    assert!(interaction.validate().is_ok());
}

#[cfg(unix)]
#[tokio::test]
async fn tokio_command_runner_clears_env_bounds_output_and_enforces_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("tempdir");
    let script = dir.path().join("probe-tool");
    fs::write(
        &script,
        "#!/bin/sh\nprintf 'LEAK=%s\\n' \"$SUPER_SECRET_PARENT\"\nprintf 'ISOLATED=%s\\n' \"$CUSTOM_VAR\"\n",
    )
    .expect("write script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");

    let runner = TokioHarnessCommandRunner;
    let mut env = BTreeMap::new();
    env.insert("CUSTOM_VAR".to_owned(), "isolated-ok".to_owned());

    let output = runner
        .run(AiHarnessCommandRequest {
            executable: script,
            args: Vec::new(),
            env,
            current_dir: None,
            timeout: Duration::from_secs(5),
            maximum_stdout_bytes: 1024,
            maximum_stderr_bytes: 1024,
        })
        .await
        .expect("run command");
    assert!(output.success);
    assert!(output.stdout.contains("LEAK=\n"));
    assert!(output.stdout.contains("ISOLATED=isolated-ok\n"));

    // Timeout enforcement test
    let slow_script = dir.path().join("slow-tool");
    fs::write(&slow_script, "#!/bin/sh\nsleep 5\n").expect("write slow script");
    fs::set_permissions(&slow_script, fs::Permissions::from_mode(0o755)).expect("chmod");
    let timed_out = runner
        .run(AiHarnessCommandRequest {
            executable: slow_script,
            args: Vec::new(),
            env: BTreeMap::new(),
            current_dir: None,
            timeout: Duration::from_millis(120),
            maximum_stdout_bytes: 1024,
            maximum_stderr_bytes: 1024,
        })
        .await;
    assert!(matches!(timed_out, Err(AiError::ProviderFailed)));
}

#[tokio::test]
async fn host_rejects_shared_profile_dirs_and_exposes_all_four_driver_catalogs() {
    let dir = tempdir().expect("tempdir");
    let shared_profile = dir.path().join("shared");
    fs::create_dir_all(&shared_profile).expect("mkdir");

    let inst_a = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("codex-a").unwrap(),
        AiHarnessDriverKind::codex(),
        "Codex A",
    )
    .unwrap()
    .with_profile_dir(&shared_profile);
    let inst_b = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("codex-b").unwrap(),
        AiHarnessDriverKind::codex(),
        "Codex B",
    )
    .unwrap()
    .with_profile_dir(&shared_profile);

    let collision = LocalHarnessControlPlaneHost::builder()
        .with_instance(inst_a)
        .with_instance(inst_b)
        .build();
    assert!(matches!(collision, Err(AiError::InvalidConfiguration(_))));

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-1").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex 1",
            )
            .unwrap(),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("claude-1").unwrap(),
                AiHarnessDriverKind::claude_code(),
                "Claude 1",
            )
            .unwrap(),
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
            .unwrap(),
        )
        .build()
        .expect("build host");

    let principal = admin_principal();
    let scope = test_scope();

    for id in ["codex-1", "claude-1", "antigravity-1", "grok-1"] {
        let models = host
            .list_models(
                &principal,
                scope.clone(),
                AiHarnessInstanceId::new(id).unwrap(),
            )
            .await
            .expect("list models");
        assert!(!models.is_empty(), "{id} should return models");
        assert!(
            models
                .iter()
                .any(|model| model.option_descriptors.iter().any(|opt| matches!(
                    opt,
                    graphql_orm_ai::AiProviderOptionDescriptor::Select {
                        role: AiProviderOptionRole::Reasoning,
                        ..
                    }
                ))),
            "{id} should include a reasoning option descriptor"
        );
    }
}

#[tokio::test]
async fn apply_update_verifies_sha256_enforces_single_flight_and_refuses_manual_origins() {
    let dir = tempdir().expect("tempdir");
    let codex_bin = dir.path().join("codex");
    write_fake_elf_binary(&codex_bin, b"binary-v1");
    let initial_sha = sha256_file_bounded(&codex_bin, 1024 * 1024).unwrap();

    let updated_payload = {
        let mut bytes = vec![0x7F, b'E', b'L', b'F'];
        bytes.extend_from_slice(b"binary-v2-upgraded");
        bytes
    };

    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let mut runner = ScriptedRunner::new(vec!["0.40.0", "0.41.0"]);
    runner.update_gate = Some(Arc::clone(&gate));
    runner.update_started = Some(Arc::clone(&started));
    runner.update_writes_bytes = Some((codex_bin.clone(), updated_payload.clone()));

    let wrapper_bin = dir.path().join("claude-shim");
    fs::write(&wrapper_bin, "#!/bin/sh\necho 1.0.0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let host = Arc::new(
        LocalHarnessControlPlaneHost::builder()
            .with_access_policy(Arc::new(AllowAllPolicy))
            .with_command_runner(Arc::new(runner))
            .with_command_limits(AiHarnessCommandLimits::default())
            .with_instance(
                AiHarnessInstanceConfig::new(
                    AiHarnessInstanceId::new("codex-native").unwrap(),
                    AiHarnessDriverKind::codex(),
                    "Codex Native",
                )
                .unwrap()
                .with_executable_path(&codex_bin)
                .with_auto_update(true)
                .with_latest_known_version("0.41.0"),
            )
            .with_instance(
                AiHarnessInstanceConfig::new(
                    AiHarnessInstanceId::new("claude-shim").unwrap(),
                    AiHarnessDriverKind::claude_code(),
                    "Claude Shim",
                )
                .unwrap()
                .with_executable_path(&wrapper_bin)
                .with_auto_update(true)
                .with_latest_known_version("2.0.0"),
            )
            .build()
            .expect("build host"),
    );

    let principal = admin_principal();
    let scope = test_scope();

    // WrapperScript is manual-only even when allow_auto_update = true
    let shim_advisory = host
        .check_update(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("claude-shim").unwrap(),
        )
        .await
        .expect("shim advisory");
    assert_eq!(
        shim_advisory.install_origin,
        AiHarnessInstallOrigin::WrapperScript
    );
    assert!(!shim_advisory.can_auto_update);
    let shim_update = host
        .apply_update(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("claude-shim").unwrap(),
        )
        .await;
    assert!(matches!(shim_update, Err(AiError::InvalidConfiguration(_))));

    // Launch first update on codex-native and verify concurrent update gets Conflict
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
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-native").unwrap(),
        )
        .await;
    assert!(matches!(second_attempt, Err(AiError::Conflict)));

    gate.notify_one();
    let outcome = first_task
        .await
        .expect("join")
        .expect("first update succeeds");
    assert_eq!(outcome.previous_version.as_deref(), Some("0.40.0"));
    assert_eq!(outcome.observed_version, "0.41.0");
    assert_eq!(outcome.observed_binary_sha256.len(), 64);
    assert_ne!(outcome.observed_binary_sha256, initial_sha);
    assert_eq!(
        outcome.observed_binary_sha256,
        sha256_file_bounded(&codex_bin, 1024 * 1024).unwrap()
    );
}

#[tokio::test]
async fn quota_consent_retention_in_band_merge_pooling_and_grok_unsupported() {
    let dir = tempdir().expect("tempdir");
    let codex_bin = dir.path().join("codex");
    write_fake_elf_binary(&codex_bin, b"codex");
    let profile_a = dir.path().join("codex-a");
    let profile_b = dir.path().join("codex-b");
    let profile_grok = dir.path().join("grok-1");
    fs::create_dir_all(&profile_a).unwrap();
    fs::create_dir_all(&profile_b).unwrap();
    fs::create_dir_all(&profile_grok).unwrap();

    fs::write(
        profile_a.join("auth.json"),
        r#"{"account_label":"alice@example.com","plan_tier":"pro","token":"secret-token-a"}"#,
    )
    .unwrap();
    fs::write(
        profile_b.join("auth.json"),
        r#"{"account_label":"bob@example.com","plan_tier":"pro","token":"secret-token-b"}"#,
    )
    .unwrap();

    let runner = Arc::new(ScriptedRunner::new(vec!["0.42.0"]));
    *runner.quota_json.write().await = Some(
        r#"{
            "zero_spend_cap": false,
            "windows": [
                {"id": "session_5h", "kind": "session", "label": "5h Session", "used_percent": 40.0, "resets_at": 2000000, "window_duration_mins": 300},
                {"id": "weekly_7d", "kind": "weekly", "label": "Weekly", "used_percent": 20.0, "resets_at": 2500000, "window_duration_mins": 10080}
            ]
        }"#
        .to_owned(),
    );

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAllPolicy))
        .with_command_runner(runner.clone())
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-a").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Alice",
            )
            .unwrap()
            .with_executable_path(&codex_bin)
            .with_profile_dir(&profile_a),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-b").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Bob",
            )
            .unwrap()
            .with_executable_path(&codex_bin)
            .with_profile_dir(&profile_b)
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-1").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok ACP",
            )
            .unwrap()
            .with_profile_dir(&profile_grok)
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .build()
        .expect("build host");

    let principal = admin_principal();
    let scope = test_scope();

    // codex-a defaults to Unset -> fail-closed needs_usage_access = true
    let blocked = host
        .quota_snapshot(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
        )
        .await
        .expect("blocked snapshot");
    assert!(blocked.needs_usage_access);
    assert!(blocked.windows.is_empty());

    // Grant consent on codex-a
    let discovered = host
        .set_usage_access(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
            AiHarnessUsageAccess::Allowed,
        )
        .await
        .expect("set usage access");
    assert_eq!(discovered.usage_access, AiHarnessUsageAccess::Allowed);
    assert_eq!(discovered.readiness, AiHarnessReadiness::Ready);

    let snap_a = host
        .quota_snapshot(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
        )
        .await
        .expect("snap a");
    assert!(!snap_a.needs_usage_access);
    assert_eq!(snap_a.windows.len(), 2);
    let fp_a = snap_a
        .credential_fingerprint
        .clone()
        .expect("sha256 fingerprint");
    assert_eq!(fp_a.len(), 64);
    assert!(!fp_a.contains("secret-token-a"));

    // In-band sparse update updates only session_5h while preserving weekly_7d
    let merged = host
        .apply_in_band_quota_update(AiHarnessQuotaUpdate {
            instance_id: AiHarnessInstanceId::new("codex-a").unwrap(),
            driver_kind: AiHarnessDriverKind::codex(),
            checked_at: snap_a.checked_at + 5,
            credential_fingerprint: Some(fp_a.clone()),
            needs_usage_access: None,
            zero_spend_cap: None,
            unavailable: AiQuotaPatch::Unchanged,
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
        .expect("in-band merge");
    assert_eq!(merged.windows.len(), 2);
    assert_eq!(merged.windows[0].used_percent, 60.0);
    assert_eq!(merged.windows[1].used_percent, 20.0);

    // Transient ProbeFailed retains previous bars when credential fingerprint matches
    *runner.quota_json.write().await = None;
    let retained = host
        .quota_snapshot(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
        )
        .await
        .expect("retained on transient failure");
    assert_eq!(
        retained.unavailable,
        Some(AiQuotaUnavailableReason::ProbeFailed)
    );
    assert_eq!(retained.windows.len(), 2);
    assert_eq!(retained.windows[0].used_percent, 60.0);

    // Restore runner for codex-b and pool across both instances
    *runner.quota_json.write().await = Some(
        r#"{
            "windows": [
                {"id": "session_5h", "kind": "session", "label": "5h Session", "used_percent": 20.0, "resets_at": 2100000, "window_duration_mins": 300},
                {"id": "weekly_7d", "kind": "weekly", "label": "Weekly", "used_percent": 10.0, "resets_at": 2500000, "window_duration_mins": 10080}
            ]
        }"#
        .to_owned(),
    );
    let snap_b = host
        .quota_snapshot(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-b").unwrap(),
        )
        .await
        .expect("snap b");
    let pooled =
        pool_harness_quotas(AiHarnessDriverKind::codex(), &[retained, snap_b]).expect("pool codex");
    assert_eq!(pooled.contributing_instance_count, 2);
    // Remaining: (40% + 80%) / 2 = 60%
    assert!((pooled.windows[0].pooled_remaining_percent - 60.0).abs() < 1e-6);

    // Grok ACP reports Unsupported honestly (no synthesized bars)
    let grok_quota = host
        .quota_snapshot(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("grok-1").unwrap(),
        )
        .await
        .expect("grok quota");
    assert_eq!(
        grok_quota.unavailable,
        Some(AiQuotaUnavailableReason::Unsupported)
    );
    assert!(grok_quota.windows.is_empty());

    // Sign-out clears external credentials and invalidates cached quota
    let signed_out = host
        .sign_out(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
        )
        .await
        .expect("sign out");
    assert!(!signed_out.signed_in);
    assert!(!profile_a.join("auth.json").exists());

    // Interactive login flow completes via callback without leaking secret in status_message
    let started = host
        .start_auth_flow(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
        )
        .await
        .expect("start flow");
    assert_eq!(started.status, AiHarnessAuthFlowStatus::Waiting);
    assert!(started.validate_status_message_contract().is_ok());
    let flow_id = started.flow_id.clone().expect("flow_id");
    let completed = host
        .submit_auth_callback(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("codex-a").unwrap(),
            AiHarnessAuthCallbackSubmission::new(
                flow_id,
                SecretString::from("oauth-code-SECRET-DO-NOT-ECHO".to_owned()),
            )
            .unwrap(),
        )
        .await
        .expect("submit callback");
    assert_eq!(completed.status, AiHarnessAuthFlowStatus::Succeeded);
    assert!(
        !completed
            .status_message
            .as_deref()
            .unwrap_or_default()
            .contains("SECRET")
    );

    // Grok credential prompt flow
    let grok_flow = host
        .start_auth_flow(
            &principal,
            scope.clone(),
            AiHarnessInstanceId::new("grok-1").unwrap(),
        )
        .await
        .expect("start grok flow");
    assert!(matches!(
        grok_flow.interaction,
        Some(AiHarnessAuthInteraction::Credentials { .. })
    ));
    let grok_done = host
        .submit_auth_credentials(
            &principal,
            scope,
            AiHarnessInstanceId::new("grok-1").unwrap(),
            grok_flow.flow_id.unwrap(),
            vec![
                AiHarnessAuthCredentialEntry::new(
                    "api_key",
                    SecretString::from("xai-SECRET-KEY-999".to_owned()),
                )
                .unwrap(),
                AiHarnessAuthCredentialEntry::new(
                    "account_label",
                    SecretString::from("grok-team".to_owned()),
                )
                .unwrap(),
            ],
        )
        .await
        .expect("submit grok credentials");
    assert_eq!(grok_done.status, AiHarnessAuthFlowStatus::Succeeded);
    let grok_status = host
        .account_status(
            &principal,
            test_scope(),
            AiHarnessInstanceId::new("grok-1").unwrap(),
        )
        .await
        .expect("grok status");
    assert!(grok_status.signed_in);
    assert_eq!(grok_status.account_label.as_deref(), Some("grok-team"));
}
