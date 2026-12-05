//! Deferred opt-in local JSONL transcript usage scanner (`local-transcript-scan`).
//!
//! Strictly compiled only when the `local-transcript-scan` Cargo feature is
//! enabled, and strictly fail-closed unless the harness instance has explicit
//! [`AiHarnessUsageAccess::Allowed`] consent.
//!
//! # Security boundaries
//!
//! - Refuses symlinks and path traversal outside `transcript_root`.
//! - Enforces hard file-count, per-file byte, per-file line, and output record
//!   ceilings.
//! - Extracts only token usage metadata (never raw prompts, messages, tool
//!   outputs, or credentials) and assigns deterministic 64-char hex SHA-256
//!   `dedupe_key`s plus local-owner [`AuthPrincipal`] attribution so external
//!   CLI sessions can feed Phase 2 usage rollups idempotently without
//!   duplicating calls already logged by `graphql-orm-ai`.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use agql_auth::AuthPrincipal;
use graphql_orm_ai::{
    AiError, AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessUsageAccess,
    MAX_AI_HARNESS_DISPLAY_BYTES,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::{AiHarnessInstanceConfig, validate_clean_absolute_path};
use crate::process::is_control_or_format;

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
/// Maximum byte length accepted for a single JSONL line (256 KiB).
const MAX_TRANSCRIPT_LINE_BYTES: usize = 256 * 1024;

/// Bounded scanning ceilings for [`scan_local_transcripts`].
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
/// Contains only token accounting, identifiers, timestamps, and local-owner
/// principal attribution — never raw prompts, responses, or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalHarnessUsageRecord {
    /// Deterministic 64-character lowercase hex SHA-256 deduplication key for
    /// idempotent ingestion into usage rollups.
    pub dedupe_key: String,
    /// Harness driver family that produced this transcript.
    pub driver_kind: AiHarnessDriverKind,
    /// Isolated harness instance identifier.
    pub instance_id: AiHarnessInstanceId,
    /// Local-owner principal subject attributed to external CLI sessions.
    pub owner_subject: String,
    /// Session or transcript identifier.
    pub session_id: String,
    /// Model identifier reported on the usage event.
    pub model_id: String,
    /// Event timestamp in Unix seconds.
    pub recorded_at: i64,
    /// Uncached input tokens.
    pub uncached_input_tokens: i64,
    /// Cached input read tokens.
    pub cached_input_tokens: i64,
    /// Cache-creation / cache-write input tokens.
    pub cache_write_input_tokens: i64,
    /// Standard output tokens.
    pub output_tokens: i64,
    /// Reasoning / thinking output tokens.
    pub reasoning_output_tokens: i64,
    /// Total tokens across all five channels (saturating sum).
    pub total_tokens: i64,
}

/// Summary and bounded usage records returned by [`scan_local_transcripts`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TranscriptScanReport {
    /// Extracted idempotent usage records deduplicated by `dedupe_key`.
    pub records: Vec<ExternalHarnessUsageRecord>,
    /// Number of regular `.jsonl` files read.
    pub files_scanned: usize,
    /// Number of entries skipped because they were symlinks or exceeded size limits.
    pub files_skipped_symlink_or_oversize: usize,
    /// Number of JSONL lines skipped because they were malformed, oversized,
    /// or carried no usage payload.
    pub lines_skipped_malformed: usize,
    /// True if `max_files`, `max_lines_per_file`, or `max_records` stopped the
    /// scan early.
    pub truncated: bool,
}

/// Scans bounded, read-only local `.jsonl` transcript files under
/// `transcript_root` for one consented harness instance.
///
/// # Errors
///
/// Returns [`AiError::Forbidden`] if `usage_access != AiHarnessUsageAccess::Allowed`,
/// or [`AiError::InvalidConfiguration`] if `instance_config`, `limits`, or
/// `transcript_root` fails validation (including symlink or non-directory roots).
pub fn scan_local_transcripts(
    instance_config: &AiHarnessInstanceConfig,
    usage_access: AiHarnessUsageAccess,
    owner: &AuthPrincipal,
    transcript_root: &Path,
    limits: &TranscriptScanLimits,
) -> Result<TranscriptScanReport, AiError> {
    if !usage_access.is_allowed() {
        return Err(AiError::Forbidden);
    }
    instance_config.validate()?;
    limits.validate()?;
    validate_clean_absolute_path(transcript_root, "transcript_root")?;

    let root_meta = fs::symlink_metadata(transcript_root).map_err(|_| {
        AiError::InvalidConfiguration("transcript_root does not exist on disk".to_owned())
    })?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(AiError::InvalidConfiguration(
            "transcript_root must be a real non-symlink directory".to_owned(),
        ));
    }

    let owner_subject = owner.subject().to_owned();
    if owner_subject.trim().is_empty() || owner_subject.chars().any(is_control_or_format) {
        return Err(AiError::InvalidInput(
            "local transcript owner principal subject is invalid".to_owned(),
        ));
    }

    let mut report = TranscriptScanReport::default();
    let mut candidate_files = Vec::new();
    collect_jsonl_files(
        transcript_root,
        transcript_root,
        0,
        limits.max_files,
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
        let meta = match fs::symlink_metadata(&full_path) {
            Ok(meta) => meta,
            Err(_) => {
                report.files_skipped_symlink_or_oversize += 1;
                continue;
            }
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > limits.max_file_bytes {
            report.files_skipped_symlink_or_oversize += 1;
            continue;
        }

        let Ok(file) = File::open(&full_path) else {
            report.files_skipped_symlink_or_oversize += 1;
            continue;
        };
        report.files_scanned += 1;

        let bounded_reader = file.take(limits.max_file_bytes);
        let mut reader = BufReader::new(bounded_reader);
        let mut line_buf = Vec::new();
        let mut line_number = 0_usize;

        loop {
            if line_number >= limits.max_lines_per_file {
                report.truncated = true;
                break;
            }
            if report.records.len() >= limits.max_records {
                report.truncated = true;
                break;
            }

            line_buf.clear();
            let Ok(bytes_read) = reader.read_until(b'\n', &mut line_buf) else {
                report.lines_skipped_malformed += 1;
                break;
            };
            if bytes_read == 0 {
                break;
            }
            line_number += 1;

            if line_buf.len() > MAX_TRANSCRIPT_LINE_BYTES {
                report.lines_skipped_malformed += 1;
                continue;
            }
            let Ok(line_str) = std::str::from_utf8(&line_buf) else {
                report.lines_skipped_malformed += 1;
                continue;
            };
            let trimmed = line_str.trim();
            if trimmed.is_empty() {
                continue;
            }

            match parse_usage_line(
                trimmed,
                instance_config,
                &owner_subject,
                &relative_path,
                line_number,
            ) {
                Some(record) => {
                    if seen_dedupe_keys.insert(record.dedupe_key.clone()) {
                        report.records.push(record);
                    }
                }
                None => {
                    report.lines_skipped_malformed += 1;
                }
            }
        }
    }

    Ok(report)
}

fn collect_jsonl_files(
    root: &Path,
    current: &Path,
    depth: usize,
    max_files: usize,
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
            collect_jsonl_files(root, &path, depth + 1, max_files, out, report)?;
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

#[derive(Deserialize)]
struct RawTranscriptLine {
    #[serde(default)]
    event_id: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    recorded_at: Option<i64>,
    #[serde(default)]
    timestamp: Option<i64>,
    #[serde(default)]
    usage: Option<RawUsageBlock>,
    #[serde(default)]
    input_tokens: Option<i64>,
    #[serde(default)]
    cached_input_tokens: Option<i64>,
    #[serde(default)]
    cache_read_input_tokens: Option<i64>,
    #[serde(default)]
    cache_write_input_tokens: Option<i64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<i64>,
    #[serde(default)]
    output_tokens: Option<i64>,
    #[serde(default)]
    reasoning_output_tokens: Option<i64>,
    #[serde(default)]
    reasoning_tokens: Option<i64>,
}

#[derive(Deserialize)]
struct RawUsageBlock {
    #[serde(default)]
    input_tokens: Option<i64>,
    #[serde(default)]
    uncached_input_tokens: Option<i64>,
    #[serde(default)]
    cached_input_tokens: Option<i64>,
    #[serde(default)]
    cache_read_input_tokens: Option<i64>,
    #[serde(default)]
    cache_write_input_tokens: Option<i64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<i64>,
    #[serde(default)]
    output_tokens: Option<i64>,
    #[serde(default)]
    reasoning_output_tokens: Option<i64>,
    #[serde(default)]
    reasoning_tokens: Option<i64>,
}

fn parse_usage_line(
    trimmed: &str,
    config: &AiHarnessInstanceConfig,
    owner_subject: &str,
    relative_path: &str,
    line_number: usize,
) -> Option<ExternalHarnessUsageRecord> {
    let parsed: RawTranscriptLine = serde_json::from_str(trimmed).ok()?;

    let (uncached_input, cached_input, cache_write_input, output, reasoning_output) =
        if let Some(usage) = parsed.usage {
            let uncached = usage
                .uncached_input_tokens
                .or(usage.input_tokens)
                .unwrap_or(0);
            let cached = usage
                .cached_input_tokens
                .or(usage.cache_read_input_tokens)
                .unwrap_or(0);
            let cache_write = usage
                .cache_write_input_tokens
                .or(usage.cache_creation_input_tokens)
                .unwrap_or(0);
            let out = usage.output_tokens.unwrap_or(0);
            let reasoning = usage
                .reasoning_output_tokens
                .or(usage.reasoning_tokens)
                .unwrap_or(0);
            (uncached, cached, cache_write, out, reasoning)
        } else if parsed.input_tokens.is_some() || parsed.output_tokens.is_some() {
            (
                parsed.input_tokens.unwrap_or(0),
                parsed
                    .cached_input_tokens
                    .or(parsed.cache_read_input_tokens)
                    .unwrap_or(0),
                parsed
                    .cache_write_input_tokens
                    .or(parsed.cache_creation_input_tokens)
                    .unwrap_or(0),
                parsed.output_tokens.unwrap_or(0),
                parsed
                    .reasoning_output_tokens
                    .or(parsed.reasoning_tokens)
                    .unwrap_or(0),
            )
        } else {
            return None;
        };

    if uncached_input < 0
        || cached_input < 0
        || cache_write_input < 0
        || output < 0
        || reasoning_output < 0
    {
        return None;
    }
    let total_tokens = uncached_input
        .saturating_add(cached_input)
        .saturating_add(cache_write_input)
        .saturating_add(output)
        .saturating_add(reasoning_output);
    if total_tokens == 0 {
        return None;
    }

    let model_id = sanitize_bounded_token(parsed.model_id.or(parsed.model).as_deref()?)?;
    let session_id = sanitize_bounded_token(
        parsed
            .session_id
            .as_deref()
            .unwrap_or(relative_path.trim_end_matches(".jsonl")),
    )?;
    let recorded_at = parsed.recorded_at.or(parsed.timestamp).unwrap_or(0);
    if recorded_at < 0 {
        return None;
    }

    let explicit_event_id = parsed
        .event_id
        .or(parsed.id)
        .and_then(|value| sanitize_bounded_token(&value));

    let dedupe_key = compute_dedupe_key(
        config.driver_kind.as_str(),
        config.instance_id.as_str(),
        &session_id,
        explicit_event_id.as_deref(),
        relative_path,
        line_number,
        recorded_at,
        &model_id,
        [
            uncached_input,
            cached_input,
            cache_write_input,
            output,
            reasoning_output,
        ],
    );

    Some(ExternalHarnessUsageRecord {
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
        reasoning_output_tokens: reasoning_output,
        total_tokens,
    })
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
    channels: [i64; 5],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai-harnesses:transcript-dedupe:v1\0");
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
    }
    hasher.update(recorded_at.to_le_bytes());
    for count in channels {
        hasher.update(count.to_le_bytes());
    }
    hex::encode(hasher.finalize())
}
