//! Tests for the deferred opt-in `local-transcript-scan` feature.

#![cfg(feature = "local-transcript-scan")]

use std::fs;
use std::sync::Arc;

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction, AiHarnessDriverKind,
    AiHarnessInstanceId, AiHarnessUsageAccess, AiScope,
};
use graphql_orm_ai_harnesses::{
    AiHarnessInstanceConfig, LocalHarnessControlPlaneHost, TranscriptScanLimits,
    scan_local_transcripts,
};
use tempfile::tempdir;
use uuid::Uuid;

struct AllowAll;

#[async_trait]
impl AiHarnessControlPlaneAccessPolicy for AllowAll {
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

fn owner() -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: "local-owner-42".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec!["user".to_owned()],
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    })
}

#[test]
fn transcript_scan_enforces_consent_idempotent_dedupe_bounds_and_no_symlinks() {
    let dir = tempdir().expect("tempdir");
    let nested = dir.path().join("sessions");
    fs::create_dir_all(&nested).unwrap();

    let log_file = nested.join("session-1.jsonl");
    fs::write(
        &log_file,
        concat!(
            r#"{"event_id":"evt-1","session_id":"sess-1","model":"gpt-5.3-codex","recorded_at":1700000100,"prompt":"SECRET USER PROMPT","usage":{"uncached_input_tokens":120,"cached_input_tokens":30,"cache_write_input_tokens":10,"output_tokens":45,"reasoning_output_tokens":15}}"#,
            "\n",
            r#"{"event_id":"evt-1","session_id":"sess-1","model":"gpt-5.3-codex","recorded_at":1700000100,"usage":{"uncached_input_tokens":120,"cached_input_tokens":30,"cache_write_input_tokens":10,"output_tokens":45,"reasoning_output_tokens":15}}"#,
            "\n",
            r#"{"session_id":"sess-1","model":"gpt-5.3-codex","timestamp":1700000200,"input_tokens":50,"cache_read_input_tokens":5,"output_tokens":20,"reasoning_tokens":5}"#,
            "\n",
            "not valid json\n",
            r#"{"type":"message","text":"no usage block here"}"#,
            "\n"
        ),
    )
    .unwrap();

    // Oversized file should be skipped safely when above max_file_bytes
    let big_file = nested.join("oversized.jsonl");
    fs::write(&big_file, "x".repeat(4096)).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tempdir().expect("outside tempdir");
        let external_log = outside.path().join("escape.jsonl");
        fs::write(
            &external_log,
            r#"{"model":"gpt-5.3-codex","input_tokens":999,"output_tokens":1}"#,
        )
        .unwrap();
        symlink(&external_log, nested.join("escape-link.jsonl")).unwrap();
    }

    let config = AiHarnessInstanceConfig::new(
        AiHarnessInstanceId::new("codex-local").unwrap(),
        AiHarnessDriverKind::codex(),
        "Codex Local",
    )
    .unwrap();
    let limits = TranscriptScanLimits {
        max_files: 16,
        max_file_bytes: 2048,
        max_lines_per_file: 100,
        max_records: 100,
    };

    // Fail closed when consent is Unset or Denied
    assert!(matches!(
        scan_local_transcripts(
            &config,
            AiHarnessUsageAccess::Unset,
            &owner(),
            dir.path(),
            &limits,
        ),
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        scan_local_transcripts(
            &config,
            AiHarnessUsageAccess::Denied,
            &owner(),
            dir.path(),
            &limits,
        ),
        Err(AiError::Forbidden)
    ));

    // Allowed scan extracts 2 unique records (duplicate evt-1 deduplicated)
    let first = scan_local_transcripts(
        &config,
        AiHarnessUsageAccess::Allowed,
        &owner(),
        dir.path(),
        &limits,
    )
    .expect("scan allowed");
    assert_eq!(first.files_scanned, 1);
    assert!(first.files_skipped_symlink_or_oversize >= 1);
    assert_eq!(first.lines_skipped_malformed, 2);
    assert_eq!(first.records.len(), 2);

    let r0 = &first.records[0];
    assert_eq!(r0.dedupe_key.len(), 64);
    assert_eq!(r0.owner_subject, "local-owner-42");
    assert_eq!(r0.uncached_input_tokens, 120);
    assert_eq!(r0.cached_input_tokens, 30);
    assert_eq!(r0.cache_write_input_tokens, 10);
    assert_eq!(r0.output_tokens, 45);
    assert_eq!(r0.reasoning_output_tokens, 15);
    assert_eq!(r0.total_tokens, 220);

    // Ensure no raw prompt text leaked into serialized ExternalHarnessUsageRecord
    let serialized = serde_json::to_string(&first.records).unwrap();
    assert!(!serialized.contains("SECRET USER PROMPT"));

    // Second scan is 100% deterministic (identical dedupe_keys)
    let second = scan_local_transcripts(
        &config,
        AiHarnessUsageAccess::Allowed,
        &owner(),
        dir.path(),
        &limits,
    )
    .expect("second scan");
    assert_eq!(first.records, second.records);
}

#[tokio::test]
async fn host_scan_instance_transcripts_enforces_consent_and_policy() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("turn.jsonl"),
        r#"{"event_id":"turn-1","model":"claude-opus-4-6","recorded_at":1700000300,"input_tokens":10,"output_tokens":20}"#,
    )
    .unwrap();

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAll))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("claude-unconsented").unwrap(),
                AiHarnessDriverKind::claude_code(),
                "Claude Unconsented",
            )
            .unwrap(),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("claude-consented").unwrap(),
                AiHarnessDriverKind::claude_code(),
                "Claude Consented",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed),
        )
        .build()
        .expect("build host");

    let denied = host
        .scan_instance_transcripts(
            &owner(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("claude-unconsented").unwrap(),
            dir.path(),
            &TranscriptScanLimits::default(),
        )
        .await;
    assert!(matches!(denied, Err(AiError::Forbidden)));

    let allowed = host
        .scan_instance_transcripts(
            &owner(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("claude-consented").unwrap(),
            dir.path(),
            &TranscriptScanLimits::default(),
        )
        .await
        .expect("consented scan");
    assert_eq!(allowed.records.len(), 1);
    assert_eq!(allowed.records[0].total_tokens, 30);
}
