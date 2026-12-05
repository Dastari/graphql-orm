//! Regression tests for the deferred opt-in `local-transcript-scan` feature
//! covering real Claude Code & Codex JSONL formats, OpenAI cached/reasoning
//! token accounting, explicit `excluded_session_ids` deduplication,
//! host-bound roots & owner attribution (S2), `O_NOFOLLOW` symlink skipping,
//! and bounded single-line buffering (B4, S2, S4).

#![cfg(feature = "local-transcript-scan")]

use std::collections::BTreeSet;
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
};
use serde_json::json;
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

fn admin_caller() -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: "admin-trigger-99".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec!["ai-admin".to_owned()],
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata::default(),
    })
}

fn rfc3339_utc(date: &str, h: u8, m: u8, s: u8) -> String {
    let sep = ':';
    format!("{date}T{h:02}{sep}{m:02}{sep}{s:02}.123Z")
}

/// B4 & S2 regression test: real Claude Code JSONL format (nested
/// `message.usage` + ISO-8601 string timestamps), streaming duplicate collapse,
/// host-bound owner attribution (not admin caller), consent gating, symlinks,
/// and oversized single-line safety.
#[tokio::test]
async fn claude_code_real_jsonl_format_consent_host_owner_and_bounds() {
    let dir = tempdir().expect("tempdir");
    let proj_dir = dir.path().join("project-alpha");
    fs::create_dir_all(&proj_dir).unwrap();

    let ts1 = rfc3339_utc("2026-11-15", 14, 22, 9);
    let ts2 = rfc3339_utc("2026-11-15", 14, 23, 0);

    // Real Claude Code assistant JSONL records (plus streaming partial chunk
    // sharing the same message.id, non-assistant user line, and oversized line).
    let line_user = json!({
        "type": "user",
        "uuid": "usr-1",
        "sessionId": "claude-sess-1",
        "timestamp": ts1,
        "message": { "role": "user", "content": "SECRET USER PROMPT TEXT" }
    });
    let line_partial = json!({
        "type": "assistant",
        "uuid": "asst-1a",
        "sessionId": "claude-sess-1",
        "timestamp": ts1,
        "message": {
            "id": "msg_01ABC",
            "model": "claude-sonnet-4-5-20250929",
            "usage": {
                "input_tokens": 120,
                "cache_creation_input_tokens": 40,
                "cache_read_input_tokens": 300,
                "output_tokens": 10
            }
        }
    });
    let line_final = json!({
        "type": "assistant",
        "uuid": "asst-1b",
        "sessionId": "claude-sess-1",
        "timestamp": ts1,
        "message": {
            "id": "msg_01ABC",
            "model": "claude-sonnet-4-5-20250929",
            "usage": {
                "input_tokens": 120,
                "cache_creation_input_tokens": 40,
                "cache_read_input_tokens": 300,
                "output_tokens": 85
            }
        }
    });
    let line_second_turn = json!({
        "type": "assistant",
        "uuid": "asst-2",
        "sessionId": "claude-sess-1",
        "timestamp": ts2,
        "message": {
            "id": "msg_02DEF",
            "model": "claude-sonnet-4-5-20250929",
            "usage": {
                "input_tokens": 50,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 400,
                "output_tokens": 30
            }
        }
    });
    let oversized_line = "x".repeat(300 * 1024);

    let content = format!(
        "{line_user}\n{line_partial}\n{line_final}\n{oversized_line}\n{line_second_turn}\nnot-json\n"
    );
    fs::write(proj_dir.join("claude-sess-1.jsonl"), content).unwrap();

    // Excluded session already logged elsewhere must be skipped
    let excluded_line = json!({
        "type": "assistant",
        "uuid": "asst-excl",
        "sessionId": "already-in-orm-1",
        "timestamp": ts2,
        "message": {
            "id": "msg_99",
            "model": "claude-sonnet-4-5-20250929",
            "usage": { "input_tokens": 999, "output_tokens": 999 }
        }
    });
    fs::write(
        proj_dir.join("already-in-orm-1.jsonl"),
        format!("{excluded_line}\n"),
    )
    .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = tempdir().unwrap();
        let escape = outside.path().join("escape.jsonl");
        fs::write(&escape, format!("{line_second_turn}\n")).unwrap();
        symlink(&escape, proj_dir.join("escape-link.jsonl")).unwrap();
    }

    let unconsented_dir = tempdir().unwrap();
    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAll))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("claude-allowed").unwrap(),
                AiHarnessDriverKind::claude_code(),
                "Claude Allowed",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed)
            .with_transcript_root(dir.path(), "alice-local-owner"),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("claude-unset").unwrap(),
                AiHarnessDriverKind::claude_code(),
                "Claude Unset",
            )
            .unwrap()
            .with_transcript_root(unconsented_dir.path(), "bob-local-owner"),
        )
        .build()
        .expect("build host");

    let mut excluded = BTreeSet::new();
    excluded.insert("already-in-orm-1".to_owned());

    // Unconsented instance fails closed with Forbidden
    let denied = host
        .scan_instance_transcripts(
            &admin_caller(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("claude-unset").unwrap(),
            &excluded,
            &TranscriptScanLimits::default(),
        )
        .await;
    assert!(matches!(denied, Err(AiError::Forbidden)));

    // Consented scan parses real Claude Code schema with host-bound owner attribution
    let report = host
        .scan_instance_transcripts(
            &admin_caller(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("claude-allowed").unwrap(),
            &excluded,
            &TranscriptScanLimits::default(),
        )
        .await
        .expect("claude scan");

    assert_eq!(report.files_skipped_already_logged, 1);
    assert_eq!(report.lines_skipped_malformed, 2); // oversized line + "not-json"
    assert_eq!(report.records.len(), 2);

    let r0 = &report.records[0];
    assert_eq!(r0.owner_subject, "alice-local-owner");
    assert_ne!(r0.owner_subject, "admin-trigger-99");
    assert_eq!(r0.model_id, "claude-sonnet-4-5-20250929");
    assert_eq!(r0.uncached_input_tokens, 120);
    assert_eq!(r0.cached_input_tokens, 300);
    assert_eq!(r0.cache_write_input_tokens, 40);
    assert_eq!(r0.output_tokens, 85); // retained final chunk, not partial 10
    assert_eq!(r0.reasoning_output_tokens, 0);
    assert_eq!(r0.total_tokens, 545);
    assert!(r0.recorded_at > 1_790_000_000);

    // No raw prompt content ever appears in output
    let serialized = serde_json::to_string(&report.records).unwrap();
    assert!(!serialized.contains("SECRET USER PROMPT TEXT"));

    // Second scan produces identical deterministic dedupe_keys
    let second = host
        .scan_instance_transcripts(
            &admin_caller(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("claude-allowed").unwrap(),
            &excluded,
            &TranscriptScanLimits::default(),
        )
        .await
        .expect("second scan");
    assert_eq!(report.records, second.records);
}

/// R2-B1, R2-S4, R2-S5, R3-L2 regression test: real Codex rollout JSONL format
/// (`source: "vscode"`, `turn_context`, `event_msg` `token_count`), exact
/// OpenAI cached & reasoning token math derived from `total_tokens`, duplicate
/// `total_token_usage` collapse, explicit `excluded_session_ids` exclusion for
/// `graphql-orm-ai` sessions, forked subagent child-first `session_meta`
/// preservation, and non-blocking FIFO skipping during directory walk (the
/// direct `O_NONBLOCK` open path is unit-tested in `src/process.rs`).
#[tokio::test]
async fn codex_real_rollout_jsonl_subtracts_cached_tokens_handles_forks_exclusions_and_fifos() {
    let dir = tempdir().expect("tempdir");
    let day_dir = dir.path().join("2026").join("11").join("15");
    fs::create_dir_all(&day_dir).unwrap();

    let ts0 = rfc3339_utc("2026-11-15", 10, 0, 0);
    let ts1 = rfc3339_utc("2026-11-15", 10, 0, 5);
    let ts2 = rfc3339_utc("2026-11-15", 10, 0, 8);
    let ts3 = rfc3339_utc("2026-11-15", 10, 0, 12);

    // 1. Real CLI Codex rollout file with two turns:
    //    - turn 1: inclusive total_tokens = 1250 (output_tokens=250 includes 100 reasoning -> 150 + 100)
    //    - duplicate consecutive total_token_usage (must be collapsed)
    //    - turn 2: disjoint total_tokens = 620 == 500 + 80 + 40 (output_tokens=80 is disjoint from 40 reasoning -> 80 + 40)
    let cli_meta = json!({
        "timestamp": ts0,
        "type": "session_meta",
        "payload": { "id": "codex-cli-sess-1", "source": "cli", "originator": "codex-cli" }
    });
    let cli_turn = json!({
        "timestamp": ts0,
        "type": "turn_context",
        "payload": { "model": "o3" }
    });
    let cli_usage = json!({
        "timestamp": ts1,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_usage_includes_reasoning": true,
                "last_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100,
                    "total_tokens": 1250
                },
                "total_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100,
                    "total_tokens": 1250
                }
            }
        }
    });
    let cli_usage_dup = json!({
        "timestamp": ts2,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_usage_includes_reasoning": true,
                "last_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100,
                    "total_tokens": 1250
                },
                "total_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100,
                    "total_tokens": 1250
                }
            }
        }
    });
    let cli_usage_non_inclusive = json!({
        "timestamp": ts3,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_usage_includes_reasoning": false,
                "last_token_usage": {
                    "input_tokens": 500,
                    "cached_input_tokens": 200,
                    "output_tokens": 80,
                    "reasoning_output_tokens": 40,
                    "total_tokens": 620
                },
                "total_token_usage": {
                    "input_tokens": 1500,
                    "cached_input_tokens": 800,
                    "output_tokens": 370,
                    "reasoning_output_tokens": 140,
                    "total_tokens": 1870
                }
            }
        }
    });
    fs::write(
        day_dir.join("rollout-1-cli.jsonl"),
        format!(
            "{cli_meta}\n{cli_turn}\n{cli_usage}\n{cli_usage_dup}\n{cli_usage_non_inclusive}\n"
        ),
    )
    .unwrap();

    // 2. Real-shaped Codex app-server rollout (real Codex writes `source: "vscode"`
    //    with the host's clientInfo.name; excluded via `excluded_session_ids`).
    let orm_logged_meta = json!({
        "timestamp": ts0,
        "type": "session_meta",
        "payload": { "id": "codex-orm-sess-2", "source": "vscode", "originator": "host-app-client" }
    });
    fs::write(
        day_dir.join("rollout-2-orm.jsonl"),
        format!("{orm_logged_meta}\n{cli_turn}\n{cli_usage}\n"),
    )
    .unwrap();

    // 3. Forked Codex subagent rollout: line 0 carries the child session_meta
    //    and line 1 carries the parent's session_meta (`codex-orm-sess-2`, which
    //    is in `excluded_session_ids`). The child rollout MUST keep its own ID
    //    and MUST NOT be dropped when the parent is excluded (R2-S5).
    let child_fork_meta = json!({
        "timestamp": ts0,
        "type": "session_meta",
        "payload": { "id": "codex-child-fork-3", "source": { "subagent": "fork" }, "originator": "codex-cli" }
    });
    fs::write(
        day_dir.join("rollout-3-fork.jsonl"),
        format!("{child_fork_meta}\n{orm_logged_meta}\n{cli_turn}\n{cli_usage}\n"),
    )
    .unwrap();

    // 4. Real Unix FIFO named `rollout-4-fifo.jsonl` in the scan directory must
    //    never hang the scan (skipped by walker; direct O_NONBLOCK open path is
    //    exercised in `process::tests::open_regular_file_nofollow_rejects_fifo_without_blocking`).
    #[cfg(unix)]
    {
        let fifo_path = day_dir.join("rollout-4-fifo.jsonl");
        let status = std::process::Command::new("/usr/bin/mkfifo")
            .arg(&fifo_path)
            .status()
            .or_else(|_| {
                std::process::Command::new("/bin/mkfifo")
                    .arg(&fifo_path)
                    .status()
            });
        if let Ok(st) = status {
            assert!(st.success(), "mkfifo failed");
        }
    }

    let grok_dir = tempdir().unwrap();
    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAll))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-local").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Local",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed)
            .with_transcript_root(dir.path(), "codex-owner-1"),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("grok-local").unwrap(),
                AiHarnessDriverKind::grok_acp(),
                "Grok Local",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed)
            .with_transcript_root(grok_dir.path(), "grok-owner-1"),
        )
        .build()
        .expect("build host");

    let mut excluded = BTreeSet::new();
    excluded.insert("codex-orm-sess-2".to_owned());

    let report = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.scan_instance_transcripts(
            &admin_caller(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("codex-local").unwrap(),
            &excluded,
            &TranscriptScanLimits::default(),
        ),
    )
    .await
    .expect("transcript scan must not hang on a FIFO")
    .expect("codex scan");

    assert_eq!(report.files_skipped_already_logged, 1);
    assert_eq!(report.records.len(), 3);

    // Record 0: CLI turn 1 (last_usage_includes_reasoning: true)
    let r0 = &report.records[0];
    assert_eq!(r0.owner_subject, "codex-owner-1");
    assert_eq!(r0.session_id, "codex-cli-sess-1");
    assert_eq!(r0.model_id, "o3");
    assert_eq!(r0.uncached_input_tokens, 400);
    assert_eq!(r0.cached_input_tokens, 600);
    assert_eq!(r0.cache_write_input_tokens, 0);
    assert_eq!(r0.output_tokens, 150);
    assert_eq!(r0.reasoning_output_tokens, 100);
    assert_eq!(r0.total_tokens, 1250);

    // Record 1: CLI turn 2 (disjoint total_tokens == 500 + 80 + 40 -> no subtraction)
    let r1 = &report.records[1];
    assert_eq!(r1.session_id, "codex-cli-sess-1");
    assert_eq!(r1.uncached_input_tokens, 300);
    assert_eq!(r1.cached_input_tokens, 200);
    assert_eq!(r1.output_tokens, 80);
    assert_eq!(r1.reasoning_output_tokens, 40);
    assert_eq!(r1.total_tokens, 620);

    // Record 2: Forked subagent retains child session_id even though parent was excluded
    let r2 = &report.records[2];
    assert_eq!(r2.session_id, "codex-child-fork-3");
    assert_eq!(r2.total_tokens, 1250);

    // Unsupported driver (Grok ACP) fails closed
    let unsupported = host
        .scan_instance_transcripts(
            &admin_caller(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("grok-local").unwrap(),
            &BTreeSet::new(),
            &TranscriptScanLimits::default(),
        )
        .await;
    assert!(matches!(unsupported, Err(AiError::InvalidConfiguration(_))));
}

/// R3-L2 regression test: Codex reasoning-token accounting derives inclusive
/// vs. disjoint semantics from each event's own `last_token_usage.total_tokens`
/// rather than guessing the unverified meaning of
/// `last_usage_includes_reasoning = false`. Covers flag `true`, flag absent,
/// and flag `false` (both inclusive and disjoint `total_tokens`, plus absent
/// `total_tokens`).
#[tokio::test]
async fn codex_reasoning_accounting_derives_from_total_tokens_across_flag_states() {
    let dir = tempdir().expect("tempdir");
    let ts0 = rfc3339_utc("2026-11-16", 9, 0, 0);
    let ts1 = rfc3339_utc("2026-11-16", 9, 0, 1);
    let ts2 = rfc3339_utc("2026-11-16", 9, 0, 2);
    let ts3 = rfc3339_utc("2026-11-16", 9, 0, 3);
    let ts4 = rfc3339_utc("2026-11-16", 9, 0, 4);
    let ts5 = rfc3339_utc("2026-11-16", 9, 0, 5);
    let ts6 = rfc3339_utc("2026-11-16", 9, 0, 6);

    let meta = json!({
        "timestamp": ts0,
        "type": "session_meta",
        "payload": { "id": "codex-reasoning-cases", "source": "cli", "originator": "codex-cli" }
    });
    let turn_ctx = json!({
        "timestamp": ts0,
        "type": "turn_context",
        "payload": { "model": "o3" }
    });

    // 1. flag = true, inclusive total_tokens (1000 + 250 = 1250) -> output 150, reasoning 100
    let e1_flag_true = json!({
        "timestamp": ts1,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_usage_includes_reasoning": true,
                "last_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100,
                    "total_tokens": 1250
                },
                "total_token_usage": {
                    "input_tokens": 1000, "cached_input_tokens": 600,
                    "output_tokens": 250, "reasoning_output_tokens": 100
                }
            }
        }
    });

    // 2. flag absent, inclusive total_tokens (1000 + 250 = 1250) -> output 150, reasoning 100
    let e2_flag_absent = json!({
        "timestamp": ts2,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100,
                    "total_tokens": 1250
                },
                "total_token_usage": {
                    "input_tokens": 2000, "cached_input_tokens": 1200,
                    "output_tokens": 500, "reasoning_output_tokens": 200
                }
            }
        }
    });

    // 3. flag = false, but total_tokens == input + output (1000 + 250 = 1250) ->
    //    MUST NOT double-count reasoning! output = 150, reasoning = 100, total = 1250
    let e3_flag_false_inclusive_total = json!({
        "timestamp": ts3,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_usage_includes_reasoning": false,
                "last_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100,
                    "total_tokens": 1250
                },
                "total_token_usage": {
                    "input_tokens": 3000, "cached_input_tokens": 1800,
                    "output_tokens": 750, "reasoning_output_tokens": 300
                }
            }
        }
    });

    // 4. flag = false AND total_tokens == input + output + reasoning (500 + 80 + 40 = 620) ->
    //    total_tokens proves disjointness: output = 80, reasoning = 40, total = 620
    let e4_flag_false_disjoint_total = json!({
        "timestamp": ts4,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_usage_includes_reasoning": false,
                "last_token_usage": {
                    "input_tokens": 500,
                    "cached_input_tokens": 200,
                    "output_tokens": 80,
                    "reasoning_output_tokens": 40,
                    "total_tokens": 620
                },
                "total_token_usage": {
                    "input_tokens": 3500, "cached_input_tokens": 2000,
                    "output_tokens": 830, "reasoning_output_tokens": 340
                }
            }
        }
    });

    // 5. flag = false with total_tokens ABSENT -> keeps OpenAI-standard inclusive
    //    default so reasoning tokens are never double-counted: output = 150, reasoning = 100, total = 1250
    let e5_flag_false_no_total = json!({
        "timestamp": ts5,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_usage_includes_reasoning": false,
                "last_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100
                },
                "total_token_usage": {
                    "input_tokens": 4500, "cached_input_tokens": 2600,
                    "output_tokens": 1080, "reasoning_output_tokens": 440
                }
            }
        }
    });

    // 6. flag absent with total_tokens ABSENT -> keeps inclusive default:
    //    output = 150, reasoning = 100, total = 1250
    let e6_flag_absent_no_total = json!({
        "timestamp": ts6,
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": {
                "last_token_usage": {
                    "input_tokens": 1000,
                    "cached_input_tokens": 600,
                    "output_tokens": 250,
                    "reasoning_output_tokens": 100
                },
                "total_token_usage": {
                    "input_tokens": 5500, "cached_input_tokens": 3200,
                    "output_tokens": 1330, "reasoning_output_tokens": 540
                }
            }
        }
    });

    fs::write(
        dir.path().join("rollout-reasoning.jsonl"),
        format!(
            "{meta}\n{turn_ctx}\n{e1_flag_true}\n{e2_flag_absent}\n{e3_flag_false_inclusive_total}\n{e4_flag_false_disjoint_total}\n{e5_flag_false_no_total}\n{e6_flag_absent_no_total}\n"
        ),
    )
    .unwrap();

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAll))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-reasoning").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Reasoning",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed)
            .with_transcript_root(dir.path(), "codex-owner-reasoning"),
        )
        .build()
        .expect("build host");

    let report = host
        .scan_instance_transcripts(
            &admin_caller(),
            AiScope::new("org", "acme"),
            AiHarnessInstanceId::new("codex-reasoning").unwrap(),
            &BTreeSet::new(),
            &TranscriptScanLimits::default(),
        )
        .await
        .expect("codex reasoning scan");

    assert_eq!(report.records.len(), 6);

    // 1. flag = true, inclusive total
    assert_eq!(report.records[0].output_tokens, 150);
    assert_eq!(report.records[0].reasoning_output_tokens, 100);
    assert_eq!(report.records[0].total_tokens, 1250);

    // 2. flag absent, inclusive total
    assert_eq!(report.records[1].output_tokens, 150);
    assert_eq!(report.records[1].reasoning_output_tokens, 100);
    assert_eq!(report.records[1].total_tokens, 1250);

    // 3. flag = false, inclusive total -> NO double-counting
    assert_eq!(report.records[2].output_tokens, 150);
    assert_eq!(report.records[2].reasoning_output_tokens, 100);
    assert_eq!(report.records[2].total_tokens, 1250);

    // 4. flag = false, disjoint total -> derived disjoint from total_tokens
    assert_eq!(report.records[3].output_tokens, 80);
    assert_eq!(report.records[3].reasoning_output_tokens, 40);
    assert_eq!(report.records[3].total_tokens, 620);

    // 5. flag = false, total_tokens absent -> safe inclusive default
    assert_eq!(report.records[4].output_tokens, 150);
    assert_eq!(report.records[4].reasoning_output_tokens, 100);
    assert_eq!(report.records[4].total_tokens, 1250);

    // 6. flag absent, total_tokens absent -> safe inclusive default
    assert_eq!(report.records[5].output_tokens, 150);
    assert_eq!(report.records[5].reasoning_output_tokens, 100);
    assert_eq!(report.records[5].total_tokens, 1250);
}

/// R3-N2 regression test: symlinked or non-directory `transcript_root` is
/// refused atomically fail-closed via `O_DIRECTORY | O_NOFOLLOW`.
#[cfg(unix)]
#[tokio::test]
async fn transcript_root_rejects_symlink_and_non_directory() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().expect("tempdir");
    let real_dir = dir.path().join("real-root");
    fs::create_dir_all(&real_dir).unwrap();
    let symlink_root = dir.path().join("link-root");
    symlink(&real_dir, &symlink_root).unwrap();

    let file_root = dir.path().join("file-root");
    fs::write(&file_root, b"not a dir").unwrap();

    let host = LocalHarnessControlPlaneHost::builder()
        .with_access_policy(Arc::new(AllowAll))
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-sym").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex Symlink Root",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed)
            .with_transcript_root(&symlink_root, "owner-1"),
        )
        .with_instance(
            AiHarnessInstanceConfig::new(
                AiHarnessInstanceId::new("codex-file").unwrap(),
                AiHarnessDriverKind::codex(),
                "Codex File Root",
            )
            .unwrap()
            .with_usage_access(AiHarnessUsageAccess::Allowed)
            .with_transcript_root(&file_root, "owner-1"),
        )
        .build()
        .expect("build host");

    for id in ["codex-sym", "codex-file"] {
        let err = host
            .scan_instance_transcripts(
                &admin_caller(),
                AiScope::new("org", "acme"),
                AiHarnessInstanceId::new(id).unwrap(),
                &BTreeSet::new(),
                &TranscriptScanLimits::default(),
            )
            .await;
        assert!(
            matches!(err, Err(AiError::InvalidConfiguration(_))),
            "{id} must refuse symlink or non-directory transcript_root"
        );
    }
}
