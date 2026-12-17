//! Deferred opt-in local JSONL transcript usage scanner (`local-transcript-scan`).
//!
//! Strictly compiled only when the `local-transcript-scan` Cargo feature is
//! enabled, reachable exclusively through
//! [`crate::LocalHarnessControlPlaneHost::scan_instance_transcripts`] (which
//! enforces both [`graphql_orm_ai::AiHarnessControlPlaneAccessPolicy`] and live
//! [`AiHarnessUsageAccess::Allowed`] consent, and uses only the host-bound
//! `transcript_root` and `transcript_owner_subject`).
//!
//! # Supported transcript formats
//!
//! - **Claude Code (`claude_code`)**: real assistant message JSONL lines with
//!   ISO-8601/RFC 3339 `timestamp`, `sessionId`, `uuid`, and
//!   `message.{id, model, usage.{input_tokens, cache_creation_input_tokens,
//!   cache_read_input_tokens, output_tokens}}`. Anthropic `input_tokens` is
//!   already uncached (disjoint from cache read/write counts).
//! - **Codex (`codex`)**: real rollout JSONL lines with `session_meta`
//!   (`payload.id` taken from the first `session_meta` so forked subagent
//!   rollouts keep the child session ID rather than inheriting the parent's),
//!   `turn_context` (`payload.model`), and `event_msg`
//!   (`payload.type == "token_count"`, `payload.info.last_token_usage`).
//!   Subtracts `cached_input_tokens` from `input_tokens`, and derives whether
//!   `output_tokens` includes `reasoning_output_tokens` from each event's own
//!   `last_token_usage.total_tokens` where present (`total == input + output`
//!   subtracts reasoning; `total == input + output + reasoning` keeps them
//!   disjoint; absent or inconsistent `total_tokens` keeps OpenAI-standard
//!   inclusive subtraction) rather than guessing the unverified semantics of
//!   `last_usage_includes_reasoning = false`.
//!   Because real Codex app-server sessions record `source: "vscode"` with
//!   whatever `clientInfo.name` the host configures, hosts running Codex
//!   through `graphql-orm-ai` in the same `CODEX_HOME` **must** pass those
//!   Codex thread IDs in `excluded_session_ids` to avoid double-counting.
//! - **Other drivers (`antigravity`, `grok_acp`, custom)**: fail closed as
//!   unsupported until verified against real transcript schemas.
//!
//! # Security boundaries
//!
//! - Opens `transcript_root` atomically with `O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK`
//!   on Unix and resolves the canonical root directly from `/proc/self/fd/<fd>`
//!   on Linux (narrowing the root-swap window between check and
//!   canonicalization).
//! - Opens every `.jsonl` file atomically with `O_NOFOLLOW | O_NONBLOCK` on
//!   Unix, `fstat`-verifies a regular file before reading (preventing FIFO
//!   hangs), and verifies that the opened descriptor stays within the canonical
//!   `transcript_root` via `/proc/self/fd/<fd>` on Linux (blocking
//!   intermediate-directory symlink swaps; non-Linux targets fall back to
//!   `fs::canonicalize`).
//! - Caps directory entries inspected per directory and bounds single-line
//!   buffering to 256 KiB before dropping oversized lines.
//! - Extracts only token accounting, identifiers, timestamps, and host-bound
//!   owner attribution — never raw prompts, responses, or credentials.

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use graphql_orm_ai::{
    AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessUsageAccess,
    MAX_AI_HARNESS_DISPLAY_BYTES,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::{AiHarnessInstanceConfig, validate_clean_absolute_path};
use crate::process::{is_control_or_format, open_regular_file_nofollow};

/// Maximum directory recursion depth allowed under a transcript root.
const MAX_TRANSCRIPT_SCAN_DEPTH: usize = 6;
/// Maximum file count allowed in [`TranscriptScanLimits`].
pub const MAX_TRANSCRIPT_SCAN_FILES: usize = 4_096;
/// Maximum per-file byte ceiling allowed in [`TranscriptScanLimits`] (128 MiB).
pub const MAX_TRANSCRIPT_SCAN_FILE_BYTES: u64 = 128 * 1024 * 1024;
/// Maximum lines scanned per file allowed in [`TranscriptScanLimits`].
pub const MAX_TRANSCRIPT_SCAN_LINES_PER_FILE: usize = 200_000;
/// Maximum records emitted per scan allowed in [`TranscriptScanLimits`].
pub const MAX_TRANSCRIPT_SCAN_RECORDS: usize = 100_000;
/// Maximum byte length buffered for any single JSONL line (256 KiB).
const MAX_TRANSCRIPT_LINE_BYTES: usize = 256 * 1024;

/// Bounded scanning ceilings for local transcript scanning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TranscriptScanLimits {
    /// Maximum number of `.jsonl` files read in one scan.
    pub max_files: usize,
    /// Maximum size in bytes of any single `.jsonl` file read.
    pub max_file_bytes: u64,
    /// Maximum number of lines inspected per file.
    pub max_lines_per_file: usize,
    /// Maximum number of [`ExternalHarnessUsageRecord`]s returned per scan.
    pub max_records: usize,
}

impl Default for TranscriptScanLimits {
    fn default() -> Self {
        Self {
            max_files: 256,
            max_file_bytes: 16 * 1024 * 1024,
            max_lines_per_file: 20_000,
            max_records: 10_000,
        }
    }
}

impl TranscriptScanLimits {
    /// Validates that every scan ceiling is positive and within hard upper
    /// bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any ceiling is zero or
    /// exceeds its compiled maximum.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.max_files == 0 || self.max_files > MAX_TRANSCRIPT_SCAN_FILES {
            return Err(AiError::InvalidConfiguration(
                "transcript scan max_files is outside allowed bounds".to_owned(),
            ));
        }
        if self.max_file_bytes == 0 || self.max_file_bytes > MAX_TRANSCRIPT_SCAN_FILE_BYTES {
            return Err(AiError::InvalidConfiguration(
                "transcript scan max_file_bytes is outside allowed bounds".to_owned(),
            ));
        }
        if self.max_lines_per_file == 0
            || self.max_lines_per_file > MAX_TRANSCRIPT_SCAN_LINES_PER_FILE
        {
            return Err(AiError::InvalidConfiguration(
                "transcript scan max_lines_per_file is outside allowed bounds".to_owned(),
            ));
        }
        if self.max_records == 0 || self.max_records > MAX_TRANSCRIPT_SCAN_RECORDS {
            return Err(AiError::InvalidConfiguration(
                "transcript scan max_records is outside allowed bounds".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Redacted, idempotent usage record extracted from a local CLI JSONL
/// transcript for one consented harness instance.
///
/// Contains only token accounting, identifiers, timestamps, and host-bound
/// owner attribution — never raw prompts, responses, or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalHarnessUsageRecord {
    /// Deterministic 64-character lowercase hex SHA-256 deduplication key for
    /// idempotent ingestion into usage rollups.
    pub dedupe_key: String,
    /// Harness driver family that produced this transcript.
    pub driver_kind: AiHarnessDriverKind,
    /// Isolated harness instance identifier.
    pub instance_id: AiHarnessInstanceId,
    /// Host-bound local-owner subject attributed to external CLI sessions.
    pub owner_subject: String,
    /// Session or transcript identifier.
    pub session_id: String,
    /// Model identifier reported on the usage event.
    pub model_id: String,
    /// Event timestamp in Unix seconds.
    pub recorded_at: i64,
    /// Uncached input tokens (for OpenAI/Codex, `input_tokens - cached_input_tokens`).
    pub uncached_input_tokens: i64,
    /// Cached input read tokens.
    pub cached_input_tokens: i64,
    /// Cache-creation / cache-write input tokens.
    pub cache_write_input_tokens: i64,
    /// Standard output tokens (for OpenAI/Codex, `output_tokens - reasoning_output_tokens`).
    pub output_tokens: i64,
    /// Reasoning / thinking output tokens.
    pub reasoning_output_tokens: i64,
    /// Total tokens across all five disjoint channels (saturating sum).
    pub total_tokens: i64,
}

/// Summary and bounded usage records returned by
/// [`crate::LocalHarnessControlPlaneHost::scan_instance_transcripts`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TranscriptScanReport {
    /// Extracted idempotent usage records deduplicated by `dedupe_key`.
    pub records: Vec<ExternalHarnessUsageRecord>,
    /// Number of regular `.jsonl` files read.
    pub files_scanned: usize,
    /// Number of entries skipped because they were symlinks or exceeded size limits.
    pub files_skipped_symlink_or_oversize: usize,
    /// Number of session files skipped because their session ID matched
    /// `excluded_session_ids`.
    pub files_skipped_already_logged: usize,
    /// Number of JSONL lines skipped because they were malformed or oversized.
    pub lines_skipped_malformed: usize,
    /// True if directory, file, line, or record ceilings stopped the scan early.
    pub truncated: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TranscriptDriverFormat {
    ClaudeCode,
    Codex,
}

/// Crate-private scanner invoked exclusively by
/// [`crate::LocalHarnessControlPlaneHost::scan_instance_transcripts`].
pub(crate) fn scan_local_transcripts(
    instance_config: &AiHarnessInstanceConfig,
    usage_access: AiHarnessUsageAccess,
    excluded_session_ids: &BTreeSet<String>,
    limits: &TranscriptScanLimits,
) -> Result<TranscriptScanReport, AiError> {
    if instance_config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
        return Err(AiError::InvalidConfiguration(
            "local transcript scanning is prohibited for `antigravity` harnesses".to_owned(),
        ));
    }
    if !usage_access.is_allowed() {
        return Err(AiError::Forbidden);
    }
    instance_config.validate()?;
    limits.validate()?;

    let format = match instance_config.driver_kind.as_str() {
        AiHarnessDriverKind::CLAUDE_CODE => TranscriptDriverFormat::ClaudeCode,
        AiHarnessDriverKind::CODEX => TranscriptDriverFormat::Codex,
        driver => {
            return Err(AiError::InvalidConfiguration(format!(
                "local transcript scanning is unsupported for driver `{driver}`"
            )));
        }
    };

    let (Some(transcript_root), Some(owner_subject)) = (
        instance_config.transcript_root.as_deref(),
        instance_config.transcript_owner_subject.as_deref(),
    ) else {
        return Err(AiError::InvalidConfiguration(
            "transcript_root and transcript_owner_subject must be configured on the instance"
                .to_owned(),
        ));
    };
    validate_clean_absolute_path(transcript_root, "transcript_root")?;

    let (_root_dir_guard, canonical_root) = open_and_canonicalize_transcript_root(transcript_root)?;

    let mut report = TranscriptScanReport::default();
    let mut candidate_files = Vec::new();
    let max_entries_per_dir = limits.max_files.saturating_mul(16).max(1024);
    collect_jsonl_files(
        &canonical_root,
        &canonical_root,
        0,
        limits.max_files,
        max_entries_per_dir,
        &mut candidate_files,
        &mut report,
    )?;
    candidate_files.sort();

    let mut seen_dedupe_keys = BTreeSet::new();

    for (relative_path, full_path) in candidate_files {
        if report.records.len() >= limits.max_records {
            report.truncated = true;
            break;
        }
        // Atomic O_NOFOLLOW | O_NONBLOCK open eliminates final-component
        // symlink TOCTOU races and prevents FIFO open hangs; verify afterwards
        // that the opened descriptor still resides within canonical_root.
        let file = match open_regular_file_nofollow(&full_path, limits.max_file_bytes) {
            Ok(file) => file,
            Err(_) => {
                report.files_skipped_symlink_or_oversize += 1;
                continue;
            }
        };
        if !opened_file_within_root(&file, &full_path, &canonical_root) {
            report.files_skipped_symlink_or_oversize += 1;
            continue;
        }
        report.files_scanned += 1;

        let bounded_reader = file.take(limits.max_file_bytes);
        let mut reader = BufReader::new(bounded_reader);

        match format {
            TranscriptDriverFormat::ClaudeCode => scan_claude_code_file(
                &mut reader,
                instance_config,
                owner_subject,
                &relative_path,
                excluded_session_ids,
                limits,
                &mut seen_dedupe_keys,
                &mut report,
            ),
            TranscriptDriverFormat::Codex => scan_codex_file(
                &mut reader,
                instance_config,
                owner_subject,
                &relative_path,
                excluded_session_ids,
                limits,
                &mut seen_dedupe_keys,
                &mut report,
            ),
        }
    }

    Ok(report)
}

enum BoundedLine {
    Eof,
    Line(Vec<u8>),
    TooLong,
}

/// Reads at most `max_line_bytes` for one line without buffering an unbounded
/// newline-free file in memory. Excess bytes up to the next `\n` (bounded by
/// the underlying `Take` reader) are discarded without growing the buffer.
fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_line_bytes: usize,
) -> std::io::Result<BoundedLine> {
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if oversized {
                Ok(BoundedLine::TooLong)
            } else if line.is_empty() {
                Ok(BoundedLine::Eof)
            } else {
                Ok(BoundedLine::Line(line))
            };
        }

        let newline_pos = available.iter().position(|&byte| byte == b'\n');
        let consume_len = match newline_pos {
            Some(idx) => idx + 1,
            None => available.len(),
        };

        if !oversized {
            if line.len().saturating_add(consume_len) > max_line_bytes {
                line.clear();
                oversized = true;
            } else {
                line.extend_from_slice(&available[..consume_len]);
            }
        }
        reader.consume(consume_len);

        if newline_pos.is_some() {
            return if oversized {
                Ok(BoundedLine::TooLong)
            } else {
                Ok(BoundedLine::Line(line))
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_claude_code_file<R: BufRead>(
    reader: &mut R,
    config: &AiHarnessInstanceConfig,
    owner_subject: &str,
    relative_path: &str,
    excluded_session_ids: &BTreeSet<String>,
    limits: &TranscriptScanLimits,
    seen_dedupe_keys: &mut BTreeSet<String>,
    report: &mut TranscriptScanReport,
) {
    let mut line_number = 0_usize;
    let mut file_records: Vec<ExternalHarnessUsageRecord> = Vec::new();

    loop {
        if line_number >= limits.max_lines_per_file {
            report.truncated = true;
            break;
        }
        if report.records.len().saturating_add(file_records.len()) >= limits.max_records {
            report.truncated = true;
            break;
        }
        let line_bytes = match read_bounded_line(reader, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLong) => {
                line_number += 1;
                report.lines_skipped_malformed += 1;
                continue;
            }
            Ok(BoundedLine::Line(bytes)) => bytes,
            Err(_) => {
                report.lines_skipped_malformed += 1;
                break;
            }
        };
        line_number += 1;
        let Ok(line_str) = std::str::from_utf8(&line_bytes) else {
            report.lines_skipped_malformed += 1;
            continue;
        };
        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            continue;
        }

        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            report.lines_skipped_malformed += 1;
            continue;
        };

        // Check session exclusion on every line carrying sessionId.
        if let Some(session_id) = value
            .get("sessionId")
            .or_else(|| value.get("session_id"))
            .and_then(Value::as_str)
            && excluded_session_ids.contains(session_id)
        {
            report.files_skipped_already_logged += 1;
            return;
        }

        if value.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }

        let Some(message) = value.get("message") else {
            continue;
        };
        let Some(usage) = message.get("usage") else {
            continue;
        };

        let Some(uncached_input) = non_negative_i64(usage.get("input_tokens")) else {
            continue;
        };
        let cached_input = non_negative_i64(usage.get("cache_read_input_tokens")).unwrap_or(0);
        let cache_write_input =
            non_negative_i64(usage.get("cache_creation_input_tokens")).unwrap_or(0);
        let Some(output) = non_negative_i64(usage.get("output_tokens")) else {
            continue;
        };
        let total_tokens = uncached_input
            .saturating_add(cached_input)
            .saturating_add(cache_write_input)
            .saturating_add(output);
        if total_tokens == 0 {
            continue;
        }

        let Some(model_id) = message
            .get("model")
            .and_then(Value::as_str)
            .and_then(sanitize_bounded_token)
        else {
            continue;
        };
        let Some(session_id) = value
            .get("sessionId")
            .or_else(|| value.get("session_id"))
            .and_then(Value::as_str)
            .and_then(sanitize_bounded_token)
            .or_else(|| sanitize_bounded_token(relative_path.trim_end_matches(".jsonl")))
        else {
            continue;
        };
        let Some(recorded_at) = parse_json_timestamp(value.get("timestamp")) else {
            continue;
        };

        let event_id = message
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| value.get("uuid").and_then(Value::as_str))
            .and_then(sanitize_bounded_token);

        let dedupe_key = compute_dedupe_key(
            config.driver_kind.as_str(),
            config.instance_id.as_str(),
            &session_id,
            event_id.as_deref(),
            relative_path,
            line_number,
            recorded_at,
            &model_id,
        );

        let record = ExternalHarnessUsageRecord {
            dedupe_key,
            driver_kind: config.driver_kind.clone(),
            instance_id: config.instance_id.clone(),
            owner_subject: owner_subject.to_owned(),
            session_id,
            model_id,
            recorded_at,
            uncached_input_tokens: uncached_input,
            cached_input_tokens: cached_input,
            cache_write_input_tokens: cache_write_input,
            output_tokens: output,
            reasoning_output_tokens: 0,
            total_tokens,
        };

        // If Claude Code emitted multiple streaming snapshots for the same
        // message.id within this file, retain the latest (largest) accounting.
        if let Some(existing) = file_records
            .iter_mut()
            .find(|item| item.dedupe_key == record.dedupe_key)
        {
            if record.total_tokens >= existing.total_tokens {
                *existing = record;
            }
        } else {
            file_records.push(record);
        }
    }

    for record in file_records {
        if report.records.len() >= limits.max_records {
            report.truncated = true;
            break;
        }
        if seen_dedupe_keys.insert(record.dedupe_key.clone()) {
            report.records.push(record);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_codex_file<R: BufRead>(
    reader: &mut R,
    config: &AiHarnessInstanceConfig,
    owner_subject: &str,
    relative_path: &str,
    excluded_session_ids: &BTreeSet<String>,
    limits: &TranscriptScanLimits,
    seen_dedupe_keys: &mut BTreeSet<String>,
    report: &mut TranscriptScanReport,
) {
    let mut line_number = 0_usize;
    let mut saw_session_meta = false;
    let mut current_session_id = sanitize_bounded_token(relative_path.trim_end_matches(".jsonl"))
        .unwrap_or_else(|| "codex-session".to_owned());
    let mut current_model_id: Option<String> = None;
    let mut last_total_signature: Option<(i64, i64, i64, i64)> = None;
    let mut file_records: Vec<ExternalHarnessUsageRecord> = Vec::new();

    loop {
        if line_number >= limits.max_lines_per_file {
            report.truncated = true;
            break;
        }
        if report.records.len().saturating_add(file_records.len()) >= limits.max_records {
            report.truncated = true;
            break;
        }
        let line_bytes = match read_bounded_line(reader, MAX_TRANSCRIPT_LINE_BYTES) {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLong) => {
                line_number += 1;
                report.lines_skipped_malformed += 1;
                continue;
            }
            Ok(BoundedLine::Line(bytes)) => bytes,
            Err(_) => {
                report.lines_skipped_malformed += 1;
                break;
            }
        };
        line_number += 1;
        let Ok(line_str) = std::str::from_utf8(&line_bytes) else {
            report.lines_skipped_malformed += 1;
            continue;
        };
        let trimmed = line_str.trim();
        if trimmed.is_empty() {
            continue;
        }

        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            report.lines_skipped_malformed += 1;
            continue;
        };

        let line_type = value.get("type").and_then(Value::as_str);
        match line_type {
            Some("session_meta") => {
                // Forked Codex rollouts emit the child session_meta on line 0
                // followed by the parent's session_meta on line 1. Keep only
                // the first session_meta ID so child usage is attributed to
                // the child session and excluding the parent never drops child
                // turns.
                if saw_session_meta {
                    continue;
                }
                saw_session_meta = true;
                let Some(payload) = value.get("payload") else {
                    continue;
                };
                if let Some(id) = payload
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(sanitize_bounded_token)
                {
                    if excluded_session_ids.contains(&id) {
                        report.files_skipped_already_logged += 1;
                        return;
                    }
                    current_session_id = id;
                }
            }
            Some("turn_context") => {
                if let Some(model) = value
                    .get("payload")
                    .and_then(|p| p.get("model"))
                    .and_then(Value::as_str)
                    .and_then(sanitize_bounded_token)
                {
                    current_model_id = Some(model);
                }
            }
            Some("event_msg") => {
                let Some(payload) = value.get("payload") else {
                    continue;
                };
                if payload.get("type").and_then(Value::as_str) != Some("token_count") {
                    continue;
                }
                let Some(info) = payload.get("info") else {
                    continue;
                };
                if info.is_null() {
                    continue;
                }

                // Codex often emits consecutive token_count events with an
                // unchanged total_token_usage (for example on rate-limit
                // updates); skip exact duplicates so turns are never double-counted.
                if let Some(total) = info.get("total_token_usage") {
                    let sig = (
                        non_negative_i64(total.get("input_tokens")).unwrap_or(0),
                        non_negative_i64(total.get("cached_input_tokens")).unwrap_or(0),
                        non_negative_i64(total.get("output_tokens")).unwrap_or(0),
                        non_negative_i64(total.get("reasoning_output_tokens")).unwrap_or(0),
                    );
                    if last_total_signature == Some(sig) {
                        continue;
                    }
                    last_total_signature = Some(sig);
                }

                let Some(last_usage) = info.get("last_token_usage") else {
                    continue;
                };
                let raw_input = non_negative_i64(last_usage.get("input_tokens")).unwrap_or(0);
                let raw_cached =
                    non_negative_i64(last_usage.get("cached_input_tokens")).unwrap_or(0);
                let raw_output = non_negative_i64(last_usage.get("output_tokens")).unwrap_or(0);
                let raw_reasoning =
                    non_negative_i64(last_usage.get("reasoning_output_tokens")).unwrap_or(0);
                let reported_total = non_negative_i64(last_usage.get("total_tokens"));

                // OpenAI / Codex `input_tokens` includes `cached_input_tokens`.
                // Derive output vs. reasoning inclusion from each event's own
                // `total_tokens` where present rather than guessing the
                // unverified meaning of `last_usage_includes_reasoning = false`.
                let cached_input = raw_cached.min(raw_input);
                let uncached_input = raw_input.saturating_sub(cached_input);
                let (output, reasoning_output) = split_codex_output_and_reasoning(
                    raw_input,
                    raw_output,
                    raw_reasoning,
                    reported_total,
                );
                let total_tokens = uncached_input
                    .saturating_add(cached_input)
                    .saturating_add(output)
                    .saturating_add(reasoning_output);
                if total_tokens == 0 {
                    continue;
                }

                let Some(model_id) = payload
                    .get("model")
                    .and_then(Value::as_str)
                    .and_then(sanitize_bounded_token)
                    .or_else(|| current_model_id.clone())
                else {
                    continue;
                };
                let Some(recorded_at) = parse_json_timestamp(value.get("timestamp")) else {
                    continue;
                };

                let dedupe_key = compute_dedupe_key(
                    config.driver_kind.as_str(),
                    config.instance_id.as_str(),
                    &current_session_id,
                    None,
                    relative_path,
                    line_number,
                    recorded_at,
                    &model_id,
                );

                file_records.push(ExternalHarnessUsageRecord {
                    dedupe_key,
                    driver_kind: config.driver_kind.clone(),
                    instance_id: config.instance_id.clone(),
                    owner_subject: owner_subject.to_owned(),
                    session_id: current_session_id.clone(),
                    model_id,
                    recorded_at,
                    uncached_input_tokens: uncached_input,
                    cached_input_tokens: cached_input,
                    cache_write_input_tokens: 0,
                    output_tokens: output,
                    reasoning_output_tokens: reasoning_output,
                    total_tokens,
                });
            }
            _ => {}
        }
    }

    for record in file_records {
        if report.records.len() >= limits.max_records {
            report.truncated = true;
            break;
        }
        if seen_dedupe_keys.insert(record.dedupe_key.clone()) {
            report.records.push(record);
        }
    }
}

/// Splits Codex `output_tokens` and `reasoning_output_tokens` into disjoint
/// channels without guessing the unverified semantics of
/// `last_usage_includes_reasoning = false`.
///
/// Decision rule:
/// - When `last_token_usage.total_tokens` is present and `raw_reasoning > 0`:
///   - `total_tokens == raw_input + raw_output` proves `output_tokens` already
///     includes `reasoning_output_tokens` (OpenAI-standard inclusive accounting),
///     so reasoning is subtracted from output.
///   - `total_tokens == raw_input + raw_output + raw_reasoning` proves
///     `output_tokens` and `reasoning_output_tokens` are already disjoint, so
///     both are kept as-is.
/// - Otherwise (including when `total_tokens` is absent, inconsistent, or
///   `last_usage_includes_reasoning` is `false` without a corroborating
///   disjoint `total_tokens`), keep OpenAI-standard inclusive subtraction so
///   reasoning tokens are never double-counted.
fn split_codex_output_and_reasoning(
    raw_input: i64,
    raw_output: i64,
    raw_reasoning: i64,
    reported_total: Option<i64>,
) -> (i64, i64) {
    if raw_reasoning == 0 {
        return (raw_output, 0);
    }
    if let Some(total) = reported_total {
        let inclusive_total = raw_input.checked_add(raw_output);
        let disjoint_total = inclusive_total.and_then(|sum| sum.checked_add(raw_reasoning));
        if inclusive_total == Some(total) {
            let reasoning = raw_reasoning.min(raw_output);
            return (raw_output.saturating_sub(reasoning), reasoning);
        }
        if disjoint_total == Some(total) {
            return (raw_output, raw_reasoning);
        }
    }
    let reasoning = raw_reasoning.min(raw_output);
    (raw_output.saturating_sub(reasoning), reasoning)
}

/// Atomically opens `transcript_root` as a real, non-symlink directory and
/// resolves its canonical path from the opened descriptor on Linux.
///
/// On Unix, opening with `O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK` eliminates the
/// race window between `symlink_metadata` and canonicalizing the final
/// component; on Linux, reading `/proc/self/fd/<fd>` resolves the exact inode
/// that was opened rather than re-traversing `transcript_root` by path.
fn open_and_canonicalize_transcript_root(
    transcript_root: &Path,
) -> Result<(Option<fs::File>, PathBuf), AiError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let root_file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(transcript_root)
            .map_err(|_| {
                AiError::InvalidConfiguration(
                    "transcript_root must be an existing real non-symlink directory".to_owned(),
                )
            })?;
        let meta = root_file.metadata().map_err(|_| {
            AiError::InvalidConfiguration("failed to stat transcript_root descriptor".to_owned())
        })?;
        if !meta.is_dir() {
            return Err(AiError::InvalidConfiguration(
                "transcript_root must be a real non-symlink directory".to_owned(),
            ));
        }

        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            let fd_link = format!("/proc/self/fd/{}", root_file.as_raw_fd());
            if let Ok(resolved) = fs::read_link(fd_link)
                && resolved.is_absolute()
            {
                return Ok((Some(root_file), resolved));
            }
        }

        let canonical_root = fs::canonicalize(transcript_root).map_err(|_| {
            AiError::InvalidConfiguration("failed to canonicalize transcript_root".to_owned())
        })?;
        Ok((Some(root_file), canonical_root))
    }

    #[cfg(not(unix))]
    {
        let root_meta = fs::symlink_metadata(transcript_root).map_err(|_| {
            AiError::InvalidConfiguration("transcript_root does not exist on disk".to_owned())
        })?;
        if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
            return Err(AiError::InvalidConfiguration(
                "transcript_root must be a real non-symlink directory".to_owned(),
            ));
        }
        let canonical_root = fs::canonicalize(transcript_root).map_err(|_| {
            AiError::InvalidConfiguration("failed to canonicalize transcript_root".to_owned())
        })?;
        Ok((None, canonical_root))
    }
}

fn opened_file_within_root(file: &std::fs::File, full_path: &Path, canonical_root: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let fd_link = format!("/proc/self/fd/{}", file.as_raw_fd());
        if let Ok(resolved) = fs::read_link(fd_link) {
            return resolved.starts_with(canonical_root);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;

    fs::canonicalize(full_path)
        .map(|resolved| resolved.starts_with(canonical_root))
        .unwrap_or(false)
}

fn non_negative_i64(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64).filter(|&count| count >= 0)
}

fn parse_json_timestamp(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(num) => num.as_i64().filter(|&ts| ts >= 0),
        Value::String(raw) => parse_rfc3339_unix_secs(raw),
        _ => None,
    }
}

/// Parses an RFC 3339 / ISO-8601 timestamp (for example
/// `2026-11-15T14:22:09.123Z` or `2026-11-15T14:22:09+02:00`) into Unix
/// seconds without external datetime crates.
fn parse_rfc3339_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 20 || s.len() > 64 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let minute: u32 = s.get(14..16)?.parse().ok()?;
    let second: u32 = s.get(17..19)?.parse().ok()?;

    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    if day > days_in_month(year, month) {
        return None;
    }

    let rest = s.get(19..)?;
    let tz = if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_end = after_dot
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(after_dot.len());
        if frac_end == 0 {
            return None;
        }
        &after_dot[frac_end..]
    } else {
        rest
    };

    let offset_secs: i64 = if tz.eq_ignore_ascii_case("Z") {
        0
    } else if tz.len() == 6 && matches!(tz.as_bytes()[0], b'+' | b'-') && tz.as_bytes()[3] == b':' {
        let sign: i64 = if tz.as_bytes()[0] == b'+' { 1 } else { -1 };
        let tz_h: i64 = tz.get(1..3)?.parse().ok()?;
        let tz_m: i64 = tz.get(4..6)?.parse().ok()?;
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        sign * (tz_h * 3600 + tz_m * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month as i64, day as i64);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600)?
        .checked_add(i64::from(minute) * 60)?
        .checked_add(i64::from(second.min(59)))?
        .checked_sub(offset_secs)?;
    (secs >= 0).then_some(secs)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn collect_jsonl_files(
    root: &Path,
    current: &Path,
    depth: usize,
    max_files: usize,
    max_entries_per_dir: usize,
    out: &mut Vec<(String, PathBuf)>,
    report: &mut TranscriptScanReport,
) -> Result<(), AiError> {
    if depth > MAX_TRANSCRIPT_SCAN_DEPTH {
        report.truncated = true;
        return Ok(());
    }
    let read_dir = fs::read_dir(current).map_err(|_| {
        AiError::InvalidConfiguration("failed to list transcript directory".to_owned())
    })?;
    let mut entries = Vec::new();
    for entry in read_dir.flatten() {
        if entries.len() >= max_entries_per_dir {
            report.truncated = true;
            break;
        }
        entries.push(entry.path());
    }
    entries.sort();

    for path in entries {
        if out.len() >= max_files {
            report.truncated = true;
            return Ok(());
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            report.files_skipped_symlink_or_oversize += 1;
            continue;
        }
        if meta.is_dir() {
            collect_jsonl_files(
                root,
                &path,
                depth + 1,
                max_files,
                max_entries_per_dir,
                out,
                report,
            )?;
        } else if meta.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let relative_str = relative.to_string_lossy().replace('\\', "/");
            out.push((relative_str, path));
        }
    }
    Ok(())
}

fn sanitize_bounded_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_AI_HARNESS_DISPLAY_BYTES
        || trimmed.chars().any(is_control_or_format)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

#[allow(clippy::too_many_arguments)]
fn compute_dedupe_key(
    driver_kind: &str,
    instance_id: &str,
    session_id: &str,
    explicit_event_id: Option<&str>,
    relative_path: &str,
    line_number: usize,
    recorded_at: i64,
    model_id: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai-harnesses:transcript-dedupe:v2\0");
    for part in [driver_kind, instance_id, session_id, model_id] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    if let Some(event_id) = explicit_event_id {
        hasher.update(b"event\0");
        hasher.update((event_id.len() as u64).to_le_bytes());
        hasher.update(event_id.as_bytes());
    } else {
        hasher.update(b"pos\0");
        hasher.update((relative_path.len() as u64).to_le_bytes());
        hasher.update(relative_path.as_bytes());
        hasher.update((line_number as u64).to_le_bytes());
        hasher.update(recorded_at.to_le_bytes());
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::{open_and_canonicalize_transcript_root, split_codex_output_and_reasoning};
    use graphql_orm_ai::AiError;
    use std::fs;

    #[test]
    fn split_codex_output_and_reasoning_handles_all_total_token_cases() {
        // Zero reasoning tokens always passes output through unchanged.
        assert_eq!(
            split_codex_output_and_reasoning(1000, 250, 0, Some(1250)),
            (250, 0)
        );
        // Inclusive total_tokens == input + output -> subtract reasoning from output.
        assert_eq!(
            split_codex_output_and_reasoning(1000, 250, 100, Some(1250)),
            (150, 100)
        );
        // Disjoint total_tokens == input + output + reasoning -> keep disjoint.
        assert_eq!(
            split_codex_output_and_reasoning(500, 80, 40, Some(620)),
            (80, 40)
        );
        // Absent total_tokens -> inclusive default (never double-count).
        assert_eq!(
            split_codex_output_and_reasoning(1000, 250, 100, None),
            (150, 100)
        );
        // Inconsistent total_tokens -> inclusive default (never double-count).
        assert_eq!(
            split_codex_output_and_reasoning(1000, 250, 100, Some(9999)),
            (150, 100)
        );
        // Clamping when reasoning exceeds output under inclusive accounting.
        assert_eq!(
            split_codex_output_and_reasoning(1000, 50, 100, Some(1050)),
            (0, 50)
        );
    }

    #[test]
    fn open_and_canonicalize_transcript_root_returns_canonical_path_and_rejects_non_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real_dir = dir.path().join("sessions");
        fs::create_dir_all(&real_dir).unwrap();

        let (fd, canonical) =
            open_and_canonicalize_transcript_root(&real_dir).expect("real dir opens");
        #[cfg(unix)]
        assert!(fd.is_some());
        assert_eq!(canonical, fs::canonicalize(&real_dir).unwrap());

        let file_path = dir.path().join("not-a-dir.jsonl");
        fs::write(&file_path, b"{}\n").unwrap();
        assert!(matches!(
            open_and_canonicalize_transcript_root(&file_path),
            Err(AiError::InvalidConfiguration(_))
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link_path = dir.path().join("link-sessions");
            symlink(&real_dir, &link_path).unwrap();
            assert!(matches!(
                open_and_canonicalize_transcript_root(&link_path),
                Err(AiError::InvalidConfiguration(_))
            ));
        }
    }
}
