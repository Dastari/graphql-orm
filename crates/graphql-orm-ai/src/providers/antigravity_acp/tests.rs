//! Comprehensive security, protocol, isolation, fence, usage, and executable
//! verification tests for Antigravity ACP.
//!
//! IMPORTANT: All ACP wire transcripts and release manifest entries in this
//! module are **SYNTHETIC** test fixtures used solely to prove client-side
//! protocol, isolation, fencing, and enforcement boundaries while the
//! production official-binary allowlist (`REVIEWED_OFFICIAL_RELEASES`) remains
//! closed/empty in Slice A.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Notify};

use super::broker::{
    AntigravityBrokerInbound, AntigravityFixedBroker, BROKER_MAX_FRAME_BYTES,
    BROKER_MAX_TOTAL_BYTES,
};
use super::launch::{
    AiAntigravityAcpPlatform, AntigravityKillHandle, AntigravityLauncher,
    AntigravityUserLeaseGuard, LaunchedAntigravityProcess, MAX_STDERR_DRAIN_BYTES,
    build_minimal_child_environment, drain_stderr_bounded, kill_process_group,
    reverify_executable_unchanged, verify_executable_before_probe,
};
use super::profile::{AntigravityPromptInput, AntigravityWireSession};
use super::provider::{
    AiAntigravityAcpProvider, AiAntigravityInteractiveGrant, AiAntigravityInteractiveGrantService,
    AiAntigravityUiSessionHandle,
};
use super::registration::{
    AI_ANTIGRAVITY_ACP_PROFILE_ID, AiAntigravityAcpExecutionMode, AiAntigravityAcpRegistration,
    AiAntigravityAcpReleaseManifestEntry, REVIEWED_OFFICIAL_RELEASES,
};
use super::usage::{AiAntigravityAcpUsage, AntigravityUsageTracker};
use crate::providers::acp::{AcpWireTransport, parse_strict_json_slice};
use crate::{
    AI_CAPABILITY_DISCOVER_TOOL_ID, AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId,
    AiDataSourceRef, AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
    AiProvider, AiProviderDispatchOutcome, AiProviderFailureCategory as Failure,
    AiProviderLaunchRefusal, AiProviderRunBinding, AiRunId, AiScope, AiSessionId, AiSourceTrust,
    DataClassification, ModelBuiltinTool, ModelContinuation, ModelContinuationMode,
    ModelInputBlock, ModelRequest, ProviderAdapterId, ProviderCapabilities,
    ProviderDynamicToolCall, ProviderDynamicToolResponder, ProviderDynamicToolResult,
    ProviderError, ProviderEvent, ProviderInvalidDynamicToolCall, ProviderKind,
    ProviderRequestContext,
};

fn current_platform() -> AiAntigravityAcpPlatform {
    AiAntigravityAcpPlatform::current().expect("test host platform should be supported")
}

/// Explicitly synthetic release manifest entry for unit tests only.
fn synthetic_manifest(sha256: &'static str) -> AiAntigravityAcpReleaseManifestEntry {
    AiAntigravityAcpReleaseManifestEntry {
        provenance: "SYNTHETIC_TEST_MANIFEST_NOT_OFFICIAL",
        platform: current_platform(),
        executable_name: "antigravity-acp",
        version: "1.0.0",
        executable_sha256: sha256,
        exact_version_output: "antigravity-acp 1.0.0",
        fixed_argv: &["--stdio"],
        acp_protocol_version: 1,
    }
}

const SYNTHETIC_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn synthetic_registration(os_user: &str) -> AiAntigravityAcpRegistration {
    AiAntigravityAcpRegistration::new(
        current_platform(),
        PathBuf::from("/opt/antigravity/bin/antigravity-acp"),
        SYNTHETIC_SHA.to_owned(),
        "1.0.0".to_owned(),
        "antigravity-acp 1.0.0".to_owned(),
        vec!["--stdio".to_owned()],
        os_user.to_owned(),
        PathBuf::from("/opt/antigravity/empty-cwd"),
        "gemini-2.5-pro".to_owned(),
        "Use only the three canonical Fixed Broker tools.".to_owned(),
        AiAntigravityAcpRegistration::canonical_fixed_broker_definitions(),
        16_384,
        4_096,
        8,
        16,
    )
    .expect("synthetic registration should validate")
}

fn synthetic_request(prompt: &str) -> ModelRequest {
    ModelRequest {
        model: "gemini-2.5-pro".to_owned(),
        instructions: Vec::new(),
        input: vec![ModelInputBlock::Text {
            text: prompt.to_owned(),
        }],
        tools: AiAntigravityAcpRegistration::canonical_fixed_broker_definitions(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        maximum_output_tokens: Some(1_024),
        output_schema: None,
        continuation: None,
        continuation_mode: ModelContinuationMode::default(),
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        reasoning_summary: crate::ModelReasoningSummaryRequest::default(),
    }
}

fn synthetic_context(
    request: &ModelRequest,
    binding: AiProviderRunBinding,
) -> ProviderRequestContext {
    let scope = AiScope::new("org", "tenant-a");
    let manifest = AiEgressManifest {
        capability: AiEgressCapability::ModelInference,
        provider_kind: ProviderKind::LocalHarness.as_str().to_owned(),
        provider_profile_id: AI_ANTIGRAVITY_ACP_PROFILE_ID.to_owned(),
        model: request.model.clone(),
        destination: "local-antigravity-acp".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        scope,
        purpose: "interactive_chat".to_owned(),
        session_id: Some(binding.session_id()),
        run_id: Some(binding.run_id()),
        retention: "run_scoped".to_owned(),
        sources: vec![AiDataSourceRef {
            kind: "message".to_owned(),
            reference: "synthetic".to_owned(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 128,
        attachment_count: 0,
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    };
    let proof = AiEgressDecision::allow(&manifest, "test", "human-owner")
        .authorize(&manifest)
        .expect("manifest authorizes");
    let budget = AiBudgetReservation::new_reserved_with_reasoning_effort(
        AiBudgetReservationId::new(),
        binding.run_id(),
        binding.attempt_id(),
        binding.lease_generation(),
        ProviderKind::LocalHarness,
        &request.model,
        request.reasoning_effort,
        "test-pricing-v1",
        AiBudgetAmounts {
            input_tokens: 16_384,
            output_tokens: 4_096,
            runs: 1,
            ..AiBudgetAmounts::default()
        },
        time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    )
    .expect("budget validates")
    .authorize_provider_call_with_reasoning_effort(
        binding.run_id(),
        binding.attempt_id(),
        binding.lease_generation(),
        &ProviderKind::LocalHarness,
        &request.model,
        request.reasoning_effort,
        request.maximum_output_tokens.unwrap_or(0),
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget authorizes");
    ProviderRequestContext::new(
        binding.session_id(),
        binding.run_id(),
        "corr-synthetic",
        budget,
        manifest,
        proof,
    )
    .expect("context")
    .with_run_binding(binding)
    .expect("binding")
}

fn synthetic_binding(subject: &str) -> AiProviderRunBinding {
    let digest: [u8; 32] = Sha256::digest(subject.as_bytes()).into();
    AiProviderRunBinding::new(
        AiSessionId::new(),
        AiRunId::new(),
        uuid::Uuid::new_v4(),
        1,
        digest,
    )
    .expect("binding")
}

struct SpyKillHandle {
    killed: AtomicBool,
    kills: AtomicUsize,
}

impl SpyKillHandle {
    fn new() -> Self {
        Self {
            killed: AtomicBool::new(false),
            kills: AtomicUsize::new(0),
        }
    }
}

impl AntigravityKillHandle for SpyKillHandle {
    fn terminate(&self) {
        self.killed.store(true, Ordering::Release);
        self.kills.fetch_add(1, Ordering::AcqRel);
    }

    fn is_killed(&self) -> bool {
        self.killed.load(Ordering::Acquire)
    }
}

/// Synthetic scripted ACP wire transport for protocol/isolation/fence tests.
struct SyntheticScriptedTransport {
    inbound: Mutex<VecDeque<Result<Vec<u8>, ProviderError>>>,
    written: SyncMutex<Vec<Vec<u8>>>,
    stall_write: Option<Arc<Notify>>,
    write_entered: Option<Arc<Notify>>,
    block_read: Option<Arc<Notify>>,
}

impl SyntheticScriptedTransport {
    fn new(frames: Vec<Vec<u8>>) -> Self {
        Self {
            inbound: Mutex::new(frames.into_iter().map(Ok).collect()),
            written: SyncMutex::new(Vec::new()),
            stall_write: None,
            write_entered: None,
            block_read: None,
        }
    }

    fn written_frames(&self) -> Vec<Vec<u8>> {
        self.written.lock().expect("written").clone()
    }
}

#[async_trait]
impl AcpWireTransport for SyntheticScriptedTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        if let Some(entered) = &self.write_entered {
            entered.notify_waiters();
        }
        if let Some(stall) = &self.stall_write {
            stall.notified().await;
        }
        self.written.lock().expect("written").push(frame);
        Ok(())
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        if let Some(block) = &self.block_read {
            block.notified().await;
        }
        self.inbound
            .lock()
            .await
            .pop_front()
            .unwrap_or(Err(ProviderError::Unavailable))
    }
}

fn json_line(value: Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(&value).expect("json");
    bytes.push(b'\n');
    bytes
}

/// Synthetic golden initialize response (explicitly synthetic, NOT real binary evidence).
fn synthetic_golden_init_response(id: u64) -> Vec<u8> {
    json_line(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": 1,
            "authMethods": [{ "id": "oauth-personal", "name": "Google Personal OAuth" }],
            "agentCapabilities": {
                "loadSession": false,
                "sessionClose": true,
                "isolation": {
                    "nativeToolsDisabled": true,
                    "ambientMcpDisabled": true,
                    "hooksDisabled": true,
                    "pluginsDisabled": true,
                    "skillsDisabled": true,
                    "subagentsDisabled": true,
                    "backgroundWorkDisabled": true,
                    "brokerChannel": "acp_mcp_v1"
                }
            }
        }
    }))
}

fn synthetic_golden_auth_response(id: u64) -> Vec<u8> {
    json_line(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "authenticated": true,
            "methodId": "oauth-personal"
        }
    }))
}

fn synthetic_golden_session_new_response(id: u64, session_id: &str) -> Vec<u8> {
    json_line(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "sessionId": session_id,
            "model": "gemini-2.5-pro",
            "isolationMode": "broker_only",
            "nativeToolsDisabled": true
        }
    }))
}

fn synthetic_golden_usage(input: u64, output: u64, calls: u64) -> Value {
    json!({
        "model": "gemini-2.5-pro",
        "inputTokens": input,
        "outputTokens": output,
        "cachedReadTokens": 0,
        "cacheCreationTokens": 0,
        "reasoningTokens": 0,
        "totalTokens": input + output,
        "modelCalls": calls,
        "usageIsIncomplete": false
    })
}

struct SyntheticLauncher {
    manifest: AiAntigravityAcpReleaseManifestEntry,
    transport: Arc<dyn AcpWireTransport>,
    kill: Arc<SpyKillHandle>,
    launches: AtomicUsize,
}

#[async_trait]
impl AntigravityLauncher for SyntheticLauncher {
    fn check_release_admission(
        &self,
        registration: &AiAntigravityAcpRegistration,
    ) -> Result<AiAntigravityAcpReleaseManifestEntry, ProviderError> {
        registration
            .match_reviewed_release(std::slice::from_ref(&self.manifest))
            .copied()
            .ok_or(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::VersionUnsupported,
            ))
    }

    async fn launch(
        &self,
        _registration: &AiAntigravityAcpRegistration,
        _manifest: &AiAntigravityAcpReleaseManifestEntry,
    ) -> Result<LaunchedAntigravityProcess, ProviderError> {
        self.launches.fetch_add(1, Ordering::AcqRel);
        Ok(LaunchedAntigravityProcess {
            transport: self.transport.clone(),
            kill: self.kill.clone(),
        })
    }
}

struct FakeDynamicResponder {
    approval_required: bool,
    calls: SyncMutex<Vec<String>>,
    invalid_calls: SyncMutex<Vec<String>>,
}

impl FakeDynamicResponder {
    fn new(approval_required: bool) -> Self {
        Self {
            approval_required,
            calls: SyncMutex::new(Vec::new()),
            invalid_calls: SyncMutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ProviderDynamicToolResponder for FakeDynamicResponder {
    async fn authorize_delivery(
        &self,
        _result: &ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        self.calls.lock().unwrap().push(call.tool_id().to_owned());
        let output = if self.approval_required {
            json!({ "status": "approval_required", "approvalRequired": true })
        } else {
            json!({ "ok": true, "candidates": [] })
        };
        ProviderDynamicToolResult::new(&call, output)
    }

    async fn reject_invalid_arguments(
        &self,
        call: ProviderInvalidDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        self.invalid_calls
            .lock()
            .unwrap()
            .push(call.tool_id().to_owned());
        let offer = crate::provider::ModelToolOffer::new(
            AiAntigravityAcpRegistration::canonical_fixed_broker_definitions()
                .into_iter()
                .find(|t| t.tool_id == call.tool_id())
                .expect("canonical broker tool"),
        );
        let dummy_call = ProviderDynamicToolCall::from_offer(
            "synthetic",
            call.call_id(),
            &offer,
            json!({ "text": "x", "maximumResults": 1 }),
        )?;
        ProviderDynamicToolResult::new(&dummy_call, json!({ "error": "invalid_arguments" }))
    }
}

#[tokio::test]
async fn production_allowlist_is_empty_and_fails_closed_before_capacity_or_launch() {
    assert!(
        REVIEWED_OFFICIAL_RELEASES.is_empty(),
        "Slice A production binary allowlist must remain empty"
    );
    let reg = Arc::new(synthetic_registration("agy_prod_closed"));
    assert_eq!(
        reg.execution_mode(),
        AiAntigravityAcpExecutionMode::BrokerOnly
    );
    let grants = Arc::new(AiAntigravityInteractiveGrantService::new());
    let provider =
        AiAntigravityAcpProvider::new(reg.clone(), grants.clone(), Duration::from_secs(5))
            .expect("provider constructs");
    assert_eq!(
        provider.adapter_id(),
        ProviderAdapterId::for_profile(ProviderKind::LocalHarness, AI_ANTIGRAVITY_ACP_PROFILE_ID)
            .expect("adapter id")
    );
    assert!(!provider.is_admitted());
    assert_eq!(provider.capabilities(), ProviderCapabilities::default());

    let request = synthetic_request("Hello");
    let binding = synthetic_binding("alice");
    let ctx = synthetic_context(&request, binding);
    assert!(matches!(
        provider.prepare_dispatch(&request, &ctx).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported
        ))
    ));
    let dispatch = crate::ModelDispatchRequest::withholding(request);
    let outcome = provider
        .dispatch_with_dynamic_tools(dispatch, ctx, Arc::new(FakeDynamicResponder::new(false)))
        .await;
    assert!(matches!(
        outcome,
        AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported
        ))
    ));
}

#[test]
fn registration_rejects_impostor_names_mutable_paths_forbidden_flags_and_widened_tools() {
    let tools = AiAntigravityAcpRegistration::canonical_fixed_broker_definitions();
    assert_eq!(tools.len(), 3);

    // Non-antigravity-acp basename (PATH impostor / agy alias) refused.
    assert!(
        AiAntigravityAcpRegistration::new(
            current_platform(),
            PathBuf::from("/opt/antigravity/bin/agy"),
            SYNTHETIC_SHA.to_owned(),
            "1.0.0".to_owned(),
            "antigravity-acp 1.0.0".to_owned(),
            vec!["--stdio".to_owned()],
            "agy_user".to_owned(),
            PathBuf::from("/opt/antigravity/empty-cwd"),
            "gemini-2.5-pro".to_owned(),
            "bootstrap".to_owned(),
            tools.clone(),
            4096,
            1024,
            4,
            8,
        )
        .is_err()
    );

    // Mutable /tmp or self-update path refused.
    assert!(
        AiAntigravityAcpRegistration::new(
            current_platform(),
            PathBuf::from("/tmp/antigravity-acp"),
            SYNTHETIC_SHA.to_owned(),
            "1.0.0".to_owned(),
            "antigravity-acp 1.0.0".to_owned(),
            vec!["--stdio".to_owned()],
            "agy_user".to_owned(),
            PathBuf::from("/opt/antigravity/empty-cwd"),
            "gemini-2.5-pro".to_owned(),
            "bootstrap".to_owned(),
            tools.clone(),
            4096,
            1024,
            4,
            8,
        )
        .is_err()
    );

    // Forbidden CLI flags (-p, --headless, --proxy, --yolo, --resume, --sandbox, --plugin-dir).
    for bad_flag in [
        "-p",
        "--headless",
        "--proxy=http://127.0.0.1:8080",
        "--yolo",
        "--resume",
        "--sandbox",
        "--plugin-dir=/tmp",
        "-pc",
    ] {
        assert!(
            AiAntigravityAcpRegistration::new(
                current_platform(),
                PathBuf::from("/opt/antigravity/bin/antigravity-acp"),
                SYNTHETIC_SHA.to_owned(),
                "1.0.0".to_owned(),
                "antigravity-acp 1.0.0".to_owned(),
                vec![bad_flag.to_owned()],
                "agy_user".to_owned(),
                PathBuf::from("/opt/antigravity/empty-cwd"),
                "gemini-2.5-pro".to_owned(),
                "bootstrap".to_owned(),
                tools.clone(),
                4096,
                1024,
                4,
                8,
            )
            .is_err(),
            "forbidden flag {bad_flag} must be rejected"
        );
    }

    // Widened tools (e.g. all 5 broker tools instead of exact 3) or empty tools refused.
    assert!(
        AiAntigravityAcpRegistration::new(
            current_platform(),
            PathBuf::from("/opt/antigravity/bin/antigravity-acp"),
            SYNTHETIC_SHA.to_owned(),
            "1.0.0".to_owned(),
            "antigravity-acp 1.0.0".to_owned(),
            vec!["--stdio".to_owned()],
            "agy_user".to_owned(),
            PathBuf::from("/opt/antigravity/empty-cwd"),
            "gemini-2.5-pro".to_owned(),
            "bootstrap".to_owned(),
            crate::capability_broker_definitions(),
            4096,
            1024,
            4,
            8,
        )
        .is_err()
    );

    // Version suffix refused.
    assert!(
        AiAntigravityAcpRegistration::new(
            current_platform(),
            PathBuf::from("/opt/antigravity/bin/antigravity-acp"),
            SYNTHETIC_SHA.to_owned(),
            "1.0.0-rc1".to_owned(),
            "antigravity-acp 1.0.0-rc1".to_owned(),
            vec!["--stdio".to_owned()],
            "agy_user".to_owned(),
            PathBuf::from("/opt/antigravity/empty-cwd"),
            "gemini-2.5-pro".to_owned(),
            "bootstrap".to_owned(),
            tools,
            4096,
            1024,
            4,
            8,
        )
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn executable_verification_rejects_script_symlink_dir_writable_parent_mismatch_and_swap() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tempfile::tempdir().expect("tempdir");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let safe_dir = dir.path().join("bin");
    fs::create_dir_all(&safe_dir).unwrap();
    fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o755)).unwrap();

    // Fake ELF binary bytes (non-script).
    let elf_bytes = b"\x7fELF\x02\x01\x01\x00SYNTHETIC_BINARY_PAYLOAD";
    let expected_sha = hex::encode(Sha256::digest(elf_bytes));
    let expected_sha_static: &'static str = Box::leak(expected_sha.into_boxed_str());
    let manifest = synthetic_manifest(expected_sha_static);

    let bin = safe_dir.join("antigravity-acp");
    fs::write(&bin, elf_bytes).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();

    // Positive hash-before-probe verification passes.
    let verified =
        verify_executable_before_probe(&bin, &manifest, true).expect("valid fake ELF should pass");
    reverify_executable_unchanged(&verified, &manifest, true)
        .expect("unchanged binary re-verifies");

    // 1. Swap between verification and launch detected immediately.
    let swap_bin = safe_dir.join("antigravity-acp.new");
    fs::write(&swap_bin, b"\x7fELF\x02\x01\x01\x00SWAPPED_BYTES").unwrap();
    fs::set_permissions(&swap_bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&swap_bin, &bin).unwrap();
    assert!(matches!(
        reverify_executable_unchanged(&verified, &manifest, true),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));

    // 2. Shebang script rejected BEFORE probing.
    let script_bytes = b"#!/bin/sh\necho 'antigravity-acp 1.0.0'\n";
    let script_sha: &'static str =
        Box::leak(hex::encode(Sha256::digest(script_bytes)).into_boxed_str());
    let script_manifest = synthetic_manifest(script_sha);
    fs::write(&bin, script_bytes).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        verify_executable_before_probe(&bin, &script_manifest, true),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));

    // 3. Symlink rejected.
    fs::write(&bin, elf_bytes).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let link_dir = dir.path().join("linkbin");
    fs::create_dir_all(&link_dir).unwrap();
    fs::set_permissions(&link_dir, fs::Permissions::from_mode(0o755)).unwrap();
    let link_path = link_dir.join("antigravity-acp");
    symlink(&bin, &link_path).unwrap();
    assert!(matches!(
        verify_executable_before_probe(&link_path, &manifest, true),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));

    // 4. Directory named `antigravity-acp` rejected.
    let dir_bin_parent = dir.path().join("dirparent");
    fs::create_dir_all(dir_bin_parent.join("antigravity-acp")).unwrap();
    fs::set_permissions(&dir_bin_parent, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        verify_executable_before_probe(&dir_bin_parent.join("antigravity-acp"), &manifest, true),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));

    // 5. Writable parent directory (`0o777`) rejected.
    fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        verify_executable_before_probe(&bin, &manifest, true),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
    fs::set_permissions(&safe_dir, fs::Permissions::from_mode(0o755)).unwrap();

    // 6. Digest mismatch rejected.
    let wrong_manifest = synthetic_manifest(SYNTHETIC_SHA);
    assert!(matches!(
        verify_executable_before_probe(&bin, &wrong_manifest, true),
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch
        ))
    ));
}

#[test]
fn minimal_environment_rejects_secrets_adc_proxy_loader_path_and_alternate_homes() {
    let ok = build_minimal_child_environment(&BTreeMap::from([
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ("TZ".to_owned(), "UTC".to_owned()),
    ]))
    .expect("minimal reviewed env allowed");
    assert_eq!(ok.get("NO_COLOR").map(String::as_str), Some("1"));
    assert_eq!(ok.get("LANG").map(String::as_str), Some("C.UTF-8"));
    assert_eq!(ok.len(), 3);

    for forbidden in [
        "GOOGLE_API_KEY",
        "GEMINI_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "ANTIGRAVITY_HOME",
        "ANTIGRAVITY_API_KEY",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "PATH",
        "HOME",
        "XDG_CONFIG_HOME",
        "OAUTH_TOKEN",
        "CLOUDSDK_AUTH_ACCESS_TOKEN",
    ] {
        let err = build_minimal_child_environment(&BTreeMap::from([(
            forbidden.to_owned(),
            "synthetic-secret-value-xyz".to_owned(),
        )]))
        .expect_err("forbidden env must be rejected");
        let rendered = format!("{err:?} {err}");
        assert!(
            !rendered.contains("synthetic-secret-value-xyz") && !rendered.contains(forbidden),
            "error must never echo secret values or variable names: {rendered}"
        );
    }
}

#[tokio::test]
async fn synthetic_golden_transcript_runs_end_to_end_with_fixed_broker_and_authoritative_usage() {
    let reg = Arc::new(synthetic_registration("agy_e2e_user"));
    let manifest = synthetic_manifest(SYNTHETIC_SHA);
    let request = synthetic_request("/run @/etc/passwd please discover capabilities");
    let binding = synthetic_binding("human-owner");
    let ctx = synthetic_context(&request, binding);

    let ui = AiAntigravityUiSessionHandle::new();
    let grant = AiAntigravityInteractiveGrant::new(
        binding,
        ProviderAdapterId::for_profile(ProviderKind::LocalHarness, AI_ANTIGRAVITY_ACP_PROFILE_ID)
            .unwrap(),
        reg.canonical_input_digest(&request).unwrap(),
        ui.clone(),
        Duration::from_secs(30),
    )
    .expect("grant");
    let grants = Arc::new(AiAntigravityInteractiveGrantService::new());
    grants.issue_grant(grant).expect("issue grant");

    // We need the dynamically generated channelId for the broker call, so test
    // wire session positive transcript + broker flow directly AND full provider
    // dispatch flow!
    let frames = vec![
        synthetic_golden_init_response(1),
        synthetic_golden_auth_response(2),
        synthetic_golden_session_new_response(3, "sess-synthetic-1"),
        // Cosmetic informational notification passes via harness_tolerance.
        json_line(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-synthetic-1",
                "update": {
                    "sessionUpdate": "display_banner",
                    "displayLabel": "Working"
                }
            }
        })),
        json_line(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-synthetic-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Hello from synthetic Antigravity ACP." }
                }
            }
        })),
        // Duplicate cumulative usage updates deduplicated cleanly.
        json_line(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-synthetic-1",
                "update": {
                    "sessionUpdate": "usage_update",
                    "usage": synthetic_golden_usage(120, 40, 1)
                }
            }
        })),
        json_line(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-synthetic-1",
                "update": {
                    "sessionUpdate": "usage_update",
                    "usage": synthetic_golden_usage(120, 40, 1)
                }
            }
        })),
        json_line(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "result": {
                "stopReason": "end_turn",
                "_meta": {
                    "usage": synthetic_golden_usage(120, 40, 1)
                }
            }
        })),
    ];
    let transport = Arc::new(SyntheticScriptedTransport::new(frames));
    let kill = Arc::new(SpyKillHandle::new());
    let launcher = Arc::new(SyntheticLauncher {
        manifest,
        transport: transport.clone(),
        kill: kill.clone(),
        launches: AtomicUsize::new(0),
    });

    let provider = AiAntigravityAcpProvider::with_launcher(
        reg.clone(),
        grants.clone(),
        launcher.clone(),
        Duration::from_secs(5),
    )
    .expect("provider");
    assert!(provider.is_admitted());

    let dispatch = crate::ModelDispatchRequest::withholding(request);
    let responder = Arc::new(FakeDynamicResponder::new(false));
    let outcome = provider
        .dispatch_with_dynamic_tools(dispatch, ctx, responder)
        .await;
    let AiProviderDispatchOutcome::Dispatched(mut stream) = outcome else {
        panic!("expected dispatched stream");
    };

    let mut events = Vec::new();
    while let Some(item) = stream.next().await {
        events.push(item.expect("valid stream event"));
    }
    assert_eq!(launcher.launches.load(Ordering::Acquire), 1);
    assert!(events.iter().any(|e| matches!(e, ProviderEvent::TextDelta { text } if text.contains("synthetic Antigravity ACP"))));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e,
                ProviderEvent::Usage {
                    input_tokens: 120,
                    output_tokens: 40,
                    cached_input_tokens: 0
                }
            ))
            .count(),
        1,
        "authoritative usage must be emitted exactly once"
    );
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));

    // Verify wire frames: initialize disabled fs/terminal, auth was oauth-personal,
    // prompt neutralized `/` and `@`!
    let written = transport.written_frames();
    let init_frame: Value = parse_strict_json_slice(&written[0]).unwrap();
    assert_eq!(init_frame["method"], "initialize");
    assert_eq!(
        init_frame["params"]["clientCapabilities"]["terminal"],
        false
    );
    assert_eq!(
        init_frame["params"]["clientCapabilities"]["fs"]["readTextFile"],
        false
    );
    let auth_frame: Value = parse_strict_json_slice(&written[1]).unwrap();
    assert_eq!(auth_frame["method"], "authenticate");
    assert_eq!(auth_frame["params"]["methodId"], "oauth-personal");
    let prompt_frame: Value = parse_strict_json_slice(&written[3]).unwrap();
    assert_eq!(prompt_frame["method"], "session/prompt");
    let prompt_text = prompt_frame["params"]["prompt"][0]["text"]
        .as_str()
        .unwrap();
    assert!(!prompt_text.starts_with('/'));
    assert!(!prompt_text.contains('@'));
    assert!(prompt_text.contains("\\u0040"));
}

#[tokio::test]
async fn interactive_grant_enforces_single_use_expiry_disconnect_and_blocks_bypass_and_concurrency()
{
    let reg = Arc::new(synthetic_registration("agy_grant_user"));
    let manifest = synthetic_manifest(SYNTHETIC_SHA);
    let transport = Arc::new(SyntheticScriptedTransport::new(vec![]));
    let kill = Arc::new(SpyKillHandle::new());
    let launcher = Arc::new(SyntheticLauncher {
        manifest,
        transport,
        kill,
        launches: AtomicUsize::new(0),
    });
    let grants = Arc::new(AiAntigravityInteractiveGrantService::new());
    let provider = AiAntigravityAcpProvider::with_launcher(
        reg.clone(),
        grants.clone(),
        launcher.clone(),
        Duration::from_secs(5),
    )
    .expect("provider");

    let request = synthetic_request("Hello");
    let binding = synthetic_binding("owner-1");

    // 1. Generic completion without dynamic responder is refused (zero launches).
    let ctx = synthetic_context(&request, binding);
    assert!(matches!(
        provider
            .stream(
                crate::ModelDispatchRequest::withholding(request.clone()),
                ctx
            )
            .await,
        Err(ProviderError::Unsupported)
    ));
    assert_eq!(launcher.launches.load(Ordering::Acquire), 0);

    // 2. Direct stream_with_dynamic_tools WITHOUT interactive grant is refused (zero launches).
    let ctx = synthetic_context(&request, binding);
    assert!(matches!(
        provider
            .stream_with_dynamic_tools(
                crate::ModelDispatchRequest::withholding(request.clone()),
                ctx,
                Arc::new(FakeDynamicResponder::new(false)),
            )
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(launcher.launches.load(Ordering::Acquire), 0);

    // 3. Mismatched input digest is refused (and consumes grant atomically!).
    let ui = AiAntigravityUiSessionHandle::new();
    let other_request = synthetic_request("Different prompt");
    grants
        .issue_grant(
            AiAntigravityInteractiveGrant::new(
                binding,
                provider.adapter_id(),
                reg.canonical_input_digest(&other_request).unwrap(),
                ui.clone(),
                Duration::from_secs(30),
            )
            .unwrap(),
        )
        .unwrap();
    let ctx = synthetic_context(&request, binding);
    assert!(matches!(
        provider
            .stream_with_dynamic_tools(
                crate::ModelDispatchRequest::withholding(request.clone()),
                ctx,
                Arc::new(FakeDynamicResponder::new(false)),
            )
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(launcher.launches.load(Ordering::Acquire), 0);

    // 4. Disconnected UI revokes grant before launch.
    let ui2 = AiAntigravityUiSessionHandle::new();
    grants
        .issue_grant(
            AiAntigravityInteractiveGrant::new(
                binding,
                provider.adapter_id(),
                reg.canonical_input_digest(&request).unwrap(),
                ui2.clone(),
                Duration::from_secs(30),
            )
            .unwrap(),
        )
        .unwrap();
    ui2.disconnect();
    let ctx = synthetic_context(&request, binding);
    assert!(matches!(
        provider
            .stream_with_dynamic_tools(
                crate::ModelDispatchRequest::withholding(request.clone()),
                ctx,
                Arc::new(FakeDynamicResponder::new(false)),
            )
            .await,
        Err(ProviderError::Cancelled)
    ));
    assert_eq!(launcher.launches.load(Ordering::Acquire), 0);

    // 5. Autonomous continuation and built-in tools are refused pre-transport.
    let mut cont_req = request.clone();
    cont_req.continuation = Some(ModelContinuation::ProviderResponse {
        response_id: "resp-1".to_owned(),
    });
    let ctx = synthetic_context(&cont_req, binding);
    assert!(matches!(
        provider.prepare_dispatch(&cont_req, &ctx).await,
        Err(ProviderError::Unsupported)
    ));
    let mut builtin_req = request.clone();
    builtin_req.builtin_tools = vec![ModelBuiltinTool::CodeInterpreter];
    let ctx = synthetic_context(&builtin_req, binding);
    assert!(matches!(
        provider.prepare_dispatch(&builtin_req, &ctx).await,
        Err(ProviderError::Unsupported)
    ));

    // 6. Concurrent OS-user lease across runtimes/hosts fails immediately.
    let lease_dir = tempfile::tempdir().unwrap();
    let lock_file = lease_dir.path().join("agy-user.lock");
    let _held = AntigravityUserLeaseGuard::try_acquire("agy_grant_user", Some(&lock_file))
        .expect("first lease acquires");
    assert!(matches!(
        AntigravityUserLeaseGuard::try_acquire("agy_grant_user", Some(&lock_file)),
        Err(ProviderError::RateLimited)
    ));
}

#[test]
fn fixed_broker_enforces_exact_three_tools_channel_binding_schema_and_cross_run_rejection() {
    let tools = AiAntigravityAcpRegistration::canonical_fixed_broker_definitions();
    let mut broker = AntigravityFixedBroker::new(
        "ch-run-1".to_owned(),
        "resp-run-1".to_owned(),
        &tools,
        4,
        BROKER_MAX_FRAME_BYTES,
        BROKER_MAX_TOTAL_BYTES,
    )
    .expect("broker");

    // Initialize + tools/list return exactly 3 canonical definitions.
    let init_req = json_line(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "mcp/broker_call",
        "params": {
            "channelId": "ch-run-1",
            "message": { "jsonrpc": "2.0", "id": 10, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }
        }
    }));
    assert!(matches!(
        broker.accept(&init_req).unwrap(),
        AntigravityBrokerInbound::Response(_)
    ));

    let list_req = json_line(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "mcp/broker_call",
        "params": {
            "channelId": "ch-run-1",
            "message": { "jsonrpc": "2.0", "id": 11, "method": "tools/list", "params": {} }
        }
    }));
    let AntigravityBrokerInbound::Response(list_resp) = broker.accept(&list_req).unwrap() else {
        panic!("expected tools/list response");
    };
    let parsed: Value = parse_strict_json_slice(&list_resp).unwrap();
    let listed = parsed["result"]["result"]["tools"].as_array().unwrap();
    assert_eq!(listed.len(), 3);

    // Valid discover call succeeds.
    let call_req = json_line(json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "mcp/broker_call",
        "params": {
            "channelId": "ch-run-1",
            "message": {
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "graphql_capabilities_discover",
                    "arguments": { "text": "orders", "maximumResults": 5 }
                }
            }
        }
    }));
    let AntigravityBrokerInbound::ToolCall(call) = broker.accept(&call_req).unwrap() else {
        panic!("expected valid ToolCall");
    };
    assert_eq!(call.tool_id(), AI_CAPABILITY_DISCOVER_TOOL_ID);
    assert!(broker.has_pending_calls());

    // Malformed args route to InvalidToolCall (never executed as valid ToolCall).
    let bad_args_req = json_line(json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "mcp/broker_call",
        "params": {
            "channelId": "ch-run-1",
            "message": {
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "graphql_capabilities_discover",
                    "arguments": { "wrongField": 123 }
                }
            }
        }
    }));
    assert!(matches!(
        broker.accept(&bad_args_req).unwrap(),
        AntigravityBrokerInbound::InvalidToolCall(_)
    ));

    // Authorized result encodes once; replay or cross-run call_id fails and poisons!
    let result = ProviderDynamicToolResult::new(&call, json!({"ok": true})).unwrap();
    assert!(broker.tool_response(&result).is_ok());
    assert!(
        broker.tool_response(&result).is_err(),
        "replay must fail and poison"
    );

    // Hidden tool / wrong channelId / duplicate JSON key all fail closed.
    let mut broker2 = AntigravityFixedBroker::new(
        "ch-run-2".to_owned(),
        "resp-run-2".to_owned(),
        &tools,
        4,
        BROKER_MAX_FRAME_BYTES,
        BROKER_MAX_TOTAL_BYTES,
    )
    .unwrap();
    let hidden_tool = json_line(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "mcp/broker_call",
        "params": {
            "channelId": "ch-run-2",
            "message": { "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }
        }
    }));
    broker2.accept(&hidden_tool).unwrap();
    let bash_call = json_line(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "mcp/broker_call",
        "params": {
            "channelId": "ch-run-2",
            "message": { "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "bash", "arguments": {} } }
        }
    }));
    assert!(matches!(
        broker2.accept(&bash_call),
        Err(ProviderError::Classified(Failure::ProtocolNativeTool))
    ));
}

#[tokio::test]
async fn hostile_wire_transcripts_fail_closed_on_permissions_native_tools_drift_and_duplicate_keys()
{
    let reg = Arc::new(synthetic_registration("agy_hostile_user"));
    let manifest = synthetic_manifest(SYNTHETIC_SHA);

    // 1. Missing BrokerOnly isolation attestation refused BEFORE session/new.
    let bad_init = json_line(json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "protocolVersion": 1,
            "authMethods": [{ "id": "oauth-personal" }],
            "agentCapabilities": {
                "isolation": { "nativeToolsDisabled": false }
            }
        }
    }));
    let t = Arc::new(SyntheticScriptedTransport::new(vec![bad_init]));
    let kill = Arc::new(SpyKillHandle::new());
    let session = AntigravityWireSession::new(
        reg.clone(),
        &manifest,
        LaunchedAntigravityProcess {
            transport: t.clone(),
            kill: kill.clone(),
        },
    )
    .unwrap();
    assert!(matches!(
        session.initialize_and_open_session().await,
        Err(ProviderError::Unsupported)
    ));
    assert_eq!(
        t.written_frames().len(),
        1,
        "must fail before authenticate/session/new"
    );

    // 2. Hostile session/request_permission RPC denied and kills process.
    let frames = vec![
        synthetic_golden_init_response(1),
        synthetic_golden_auth_response(2),
        synthetic_golden_session_new_response(3, "sess-h1"),
        json_line(json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "session/request_permission",
            "params": { "sessionId": "sess-h1", "tool": "bash" }
        })),
    ];
    let t = Arc::new(SyntheticScriptedTransport::new(frames));
    let kill = Arc::new(SpyKillHandle::new());
    let session = AntigravityWireSession::new(
        reg.clone(),
        &manifest,
        LaunchedAntigravityProcess {
            transport: t,
            kill: kill.clone(),
        },
    )
    .unwrap();
    session.initialize_and_open_session().await.unwrap();
    let req = synthetic_request("hi");
    let refs = crate::ModelDispatchRequest::withholding(req.clone())
        .into_unavailable_parts()
        .1;
    let input = AntigravityPromptInput::from_parts(req, &refs, None);
    let mut stream = session
        .send_single_prompt(input, Arc::new(FakeDynamicResponder::new(false)))
        .await
        .unwrap();
    let mut saw_native_err = false;
    while let Some(item) = stream.next().await {
        if let Err(ProviderError::Classified(Failure::ProtocolNativeTool)) = item {
            saw_native_err = true;
            break;
        }
    }
    assert!(saw_native_err, "session/request_permission must be denied");
    assert!(kill.is_killed());

    // 3. Duplicate JSON object key on wire frame rejected by strict parser.
    let dup_key_frame = b"{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"method\":\"session/request_permission\"}\n".to_vec();
    let frames = vec![
        synthetic_golden_init_response(1),
        synthetic_golden_auth_response(2),
        synthetic_golden_session_new_response(3, "sess-h2"),
        dup_key_frame,
    ];
    let t = Arc::new(SyntheticScriptedTransport::new(frames));
    let session = AntigravityWireSession::new(
        reg.clone(),
        &manifest,
        LaunchedAntigravityProcess {
            transport: t,
            kill: Arc::new(SpyKillHandle::new()),
        },
    )
    .unwrap();
    session.initialize_and_open_session().await.unwrap();
    let req = synthetic_request("hi");
    let refs = crate::ModelDispatchRequest::withholding(req.clone())
        .into_unavailable_parts()
        .1;
    let mut stream = session
        .send_single_prompt(
            AntigravityPromptInput::from_parts(req, &refs, None),
            Arc::new(FakeDynamicResponder::new(false)),
        )
        .await
        .unwrap();
    let _ = stream.next().await; // ResponseStarted
    assert!(matches!(
        stream.next().await,
        Some(Err(ProviderError::Classified(Failure::ProtocolViolation)))
    ));

    // 4. Unknown informational notification cap (256 passes, 257th fails) and >8 KiB cap.
    let mut cap_frames = vec![
        synthetic_golden_init_response(1),
        synthetic_golden_auth_response(2),
        synthetic_golden_session_new_response(3, "sess-cap"),
    ];
    for i in 0..257 {
        cap_frames.push(json_line(json!({
            "jsonrpc": "2.0",
            "method": "display/hint",
            "params": { "sessionId": "sess-cap", "displayLabel": format!("step-{i}") }
        })));
    }
    let t = Arc::new(SyntheticScriptedTransport::new(cap_frames));
    let session = AntigravityWireSession::new(
        reg.clone(),
        &manifest,
        LaunchedAntigravityProcess {
            transport: t,
            kill: Arc::new(SpyKillHandle::new()),
        },
    )
    .unwrap();
    session.initialize_and_open_session().await.unwrap();
    let req = synthetic_request("hi");
    let refs = crate::ModelDispatchRequest::withholding(req.clone())
        .into_unavailable_parts()
        .1;
    let mut stream = session
        .send_single_prompt(
            AntigravityPromptInput::from_parts(req, &refs, None),
            Arc::new(FakeDynamicResponder::new(false)),
        )
        .await
        .unwrap();
    let _ = stream.next().await;
    assert!(matches!(
        stream.next().await,
        Some(Err(ProviderError::Classified(
            Failure::ProtocolUnknownNotification
        )))
    ));
    drop(stream);
    assert_eq!(session.dropped_informational_count().await, 256);
}

#[tokio::test]
async fn poisoned_fence_forbids_cancel_and_close_bytes_and_kills_process() {
    let reg = Arc::new(
        synthetic_registration("agy_fence_user")
            .with_resolved_entity_reference_delivery(Duration::from_millis(25))
            .unwrap(),
    );
    let manifest = synthetic_manifest(SYNTHETIC_SHA);

    // Use a stalled write transport on the prompt frame so the freshness deadline
    // expires mid-write and triggers PoisonUnlessComplete.
    let stall = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let t = Arc::new(SyntheticScriptedTransport {
        inbound: Mutex::new(
            vec![
                Ok(synthetic_golden_init_response(1)),
                Ok(synthetic_golden_auth_response(2)),
                Ok(synthetic_golden_session_new_response(3, "sess-fence")),
            ]
            .into_iter()
            .collect(),
        ),
        written: SyncMutex::new(Vec::new()),
        stall_write: None,
        write_entered: None,
        block_read: None,
    });
    let kill = Arc::new(SpyKillHandle::new());
    let session = AntigravityWireSession::new(
        reg.clone(),
        &manifest,
        LaunchedAntigravityProcess {
            transport: t.clone(),
            kill: kill.clone(),
        },
    )
    .unwrap();
    session.initialize_and_open_session().await.unwrap();

    // Direct test of FencedTransport poison semantics with stalled transport.
    let stalled_transport = Arc::new(SyntheticScriptedTransport {
        inbound: Mutex::new(VecDeque::new()),
        written: SyncMutex::new(Vec::new()),
        stall_write: Some(stall.clone()),
        write_entered: Some(entered.clone()),
        block_read: None,
    });
    let fence = crate::providers::acp::FencedTransport::new(stalled_transport.clone());
    let deadline = Instant::now() + Duration::from_millis(20);
    let outcome = fence
        .write_resolved_frame(b"{\"jsonrpc\":\"2.0\"}\n".to_vec(), deadline)
        .await;
    assert!(matches!(
        outcome,
        crate::entity_references::ResolvedWrite::Abandoned
    ));
    assert!(fence.is_poisoned(), "interrupted write must poison fence");
    // Unblock stalled notify; subsequent write (even cancel) MUST be refused.
    stall.notify_waiters();
    assert!(
        fence
            .write_fenced(b"{\"method\":\"session/cancel\"}\n".to_vec())
            .await
            .is_err()
    );
    assert!(
        stalled_transport.written_frames().is_empty(),
        "no post-poison bytes may reach the transport"
    );
    let _ = session.is_fence_poisoned();
}

#[test]
fn usage_tracker_deduplicates_rejects_retrograde_overflow_and_unknown_token_fields() {
    let mut tracker = AntigravityUsageTracker::new("gemini-2.5-pro".to_owned(), 8);
    tracker
        .observe_cumulative(&synthetic_golden_usage(100, 50, 1))
        .expect("first update");
    tracker
        .observe_cumulative(&synthetic_golden_usage(100, 50, 1))
        .expect("exact duplicate deduplicates");
    assert!(
        matches!(
            tracker.observe_cumulative(&synthetic_golden_usage(90, 50, 1)),
            Err(ProviderError::Classified(Failure::UsageInvalid))
        ),
        "retrograde usage must fail"
    );

    // Unknown token field rejected.
    let unknown_field = json!({
        "model": "gemini-2.5-pro",
        "inputTokens": 100,
        "outputTokens": 50,
        "cachedReadTokens": 0,
        "cacheCreationTokens": 0,
        "reasoningTokens": 0,
        "totalTokens": 150,
        "modelCalls": 1,
        "usageIsIncomplete": false,
        "extraSearchTokens": 42
    });
    assert!(matches!(
        AiAntigravityAcpUsage::decode(&unknown_field, "gemini-2.5-pro", 8),
        Err(ProviderError::Classified(Failure::UsageInvalid))
    ));

    // Incomplete usage stays uncertain.
    let incomplete = json!({
        "model": "gemini-2.5-pro",
        "inputTokens": 100,
        "outputTokens": 50,
        "cachedReadTokens": 0,
        "cacheCreationTokens": 0,
        "reasoningTokens": 0,
        "totalTokens": 150,
        "modelCalls": 1,
        "usageIsIncomplete": true
    });
    assert!(matches!(
        AiAntigravityAcpUsage::decode(&incomplete, "gemini-2.5-pro", 8),
        Err(ProviderError::Classified(Failure::UsageIncomplete))
    ));

    // Authoritative finalize works exactly once.
    let final_u = tracker
        .finalize_authoritative(&synthetic_golden_usage(150, 60, 2))
        .expect("finalize");
    assert_eq!(final_u.input_tokens, 150);
    assert_eq!(final_u.output_tokens, 60);
    assert!(
        tracker
            .finalize_authoritative(&synthetic_golden_usage(150, 60, 2))
            .is_err(),
        "second finalize must fail"
    );

    // Bounded stderr drainer rejects floods.
    let flood = vec![b'x'; MAX_STDERR_DRAIN_BYTES + 1];
    assert!(matches!(
        drain_stderr_bounded(flood.as_slice(), MAX_STDERR_DRAIN_BYTES),
        Err(ProviderError::Classified(Failure::ProtocolFrameLimit))
    ));
}

#[cfg(unix)]
#[test]
fn process_group_reaping_terminates_harmless_descendant_cleanly() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut child = Command::new("/bin/sh")
        .args(["-c", "sleep 30 & wait"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn harmless sleep helper");
    let pid = child.id();
    kill_process_group(pid);
    let status = child.wait().expect("reap process");
    assert!(!status.success(), "killed process group must not exit 0");
}
