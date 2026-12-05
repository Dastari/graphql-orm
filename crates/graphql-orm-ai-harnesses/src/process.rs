//! Hardened shell-free subprocess execution, executable verification, install
//! origin detection, terminal excerpt sanitization, and bounded SHA-256 helpers.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use graphql_orm_ai::{AiError, AiHarnessInstallOrigin, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::config::validate_clean_absolute_path;

/// Direct, shell-free subprocess execution request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiHarnessCommandRequest {
    /// Clean absolute path to the executable (never invoked via a shell).
    pub executable: PathBuf,
    /// Fixed argument vector passed directly to `exec`.
    pub args: Vec<String>,
    /// Minimal explicit environment map (inherited process env is cleared).
    pub env: BTreeMap<String, String>,
    /// Optional working directory for the child process.
    pub current_dir: Option<PathBuf>,
    /// Hard wall-clock timeout before the child is terminated.
    pub timeout: Duration,
    /// Maximum UTF-8 bytes retained from stdout.
    pub maximum_stdout_bytes: usize,
    /// Maximum UTF-8 bytes retained from stderr.
    pub maximum_stderr_bytes: usize,
}

/// Bounded output captured from a direct subprocess execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiHarnessCommandOutput {
    /// Process exit status code, if terminated normally.
    pub exit_code: Option<i32>,
    /// Whether the process exited with status 0.
    pub success: bool,
    /// Lossy UTF-8 stdout truncated to `maximum_stdout_bytes`.
    pub stdout: String,
    /// Lossy UTF-8 stderr truncated to `maximum_stderr_bytes`.
    pub stderr: String,
    /// Whether additional stdout bytes were dropped beyond the ceiling.
    pub stdout_truncated: bool,
    /// Whether additional stderr bytes were dropped beyond the ceiling.
    pub stderr_truncated: bool,
}

/// Abstraction over shell-free local command execution for deterministic tests
/// and production [`TokioHarnessCommandRunner`] execution.
#[async_trait]
pub trait AiHarnessCommandRunner: Send + Sync {
    /// Executes one direct, shell-free command under bounded timeout and I/O
    /// limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if the executable path is
    /// invalid or cannot be spawned, or [`AiError::ProviderFailed`] when the
    /// subprocess times out or encounters an I/O failure.
    async fn run(
        &self,
        request: AiHarnessCommandRequest,
    ) -> Result<AiHarnessCommandOutput, AiError>;
}

/// Production shell-free subprocess runner backed by [`tokio::process::Command`].
///
/// Always clears inherited environment variables (`env_clear()`), detaches
/// stdin (`Stdio::null()`), enforces `kill_on_drop(true)`, bounds stdout/stderr
/// reads, and enforces the caller's wall-clock timeout.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioHarnessCommandRunner;

#[async_trait]
impl AiHarnessCommandRunner for TokioHarnessCommandRunner {
    async fn run(
        &self,
        request: AiHarnessCommandRequest,
    ) -> Result<AiHarnessCommandOutput, AiError> {
        validate_clean_absolute_path(&request.executable, "command executable")?;
        if let Some(dir) = &request.current_dir {
            validate_clean_absolute_path(dir, "command current_dir")?;
        }

        let mut command = Command::new(&request.executable);
        command
            .args(&request.args)
            .env_clear()
            .envs(&request.env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = &request.current_dir {
            command.current_dir(dir);
        }

        let mut child = command.spawn().map_err(|_| {
            AiError::InvalidConfiguration("failed to spawn AI harness executable".to_owned())
        })?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let execution = async {
            let stdout_fut = async {
                match stdout_pipe {
                    Some(pipe) => read_bounded(pipe, request.maximum_stdout_bytes).await,
                    None => Ok((Vec::new(), false)),
                }
            };
            let stderr_fut = async {
                match stderr_pipe {
                    Some(pipe) => read_bounded(pipe, request.maximum_stderr_bytes).await,
                    None => Ok((Vec::new(), false)),
                }
            };
            let status_fut = child.wait();
            let (stdout_res, stderr_res, status_res) =
                tokio::join!(stdout_fut, stderr_fut, status_fut);
            let (stdout_bytes, stdout_truncated) = stdout_res?;
            let (stderr_bytes, stderr_truncated) = stderr_res?;
            let status = status_res.map_err(|_| AiError::ProviderFailed)?;
            Ok::<AiHarnessCommandOutput, AiError>(AiHarnessCommandOutput {
                exit_code: status.code(),
                success: status.success(),
                stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
                stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
                stdout_truncated,
                stderr_truncated,
            })
        };

        match tokio::time::timeout(request.timeout, execution).await {
            Ok(result) => result,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                Err(AiError::ProviderFailed)
            }
        }
    }
}

async fn read_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> Result<(Vec<u8>, bool), AiError> {
    let mut output = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut truncated = false;
    // Drain bounded excess bytes so a noisy child does not block on a full pipe,
    // while capping total drained volume to avoid unbounded CPU/IO consumption.
    let drain_cap = limit.saturating_mul(4).max(64 * 1024);
    let mut total_read = 0_usize;
    loop {
        let count = reader
            .read(&mut chunk)
            .await
            .map_err(|_| AiError::ProviderFailed)?;
        if count == 0 {
            break;
        }
        total_read = total_read.saturating_add(count);
        if output.len() < limit {
            let remaining = limit - output.len();
            let take = count.min(remaining);
            output.extend_from_slice(&chunk[..take]);
            if count > take {
                truncated = true;
            }
        } else {
            truncated = true;
            if total_read >= drain_cap {
                break;
            }
        }
    }
    Ok((output, truncated))
}

/// Verifies on disk that `path` is a clean absolute path to an executable
/// regular file that is not world-writable and does not reside in a
/// world-writable directory.
///
/// When `require_no_symlink` is `true` (mandatory for reviewed updater
/// executables), symlinks are refused outright.
///
/// # Security boundary
///
/// On Unix, this validates permissions at check time against accidental
/// world-writable locations and symlink indirection; operators remain
/// responsible for OS-level DAC/MAC confinement of host binary directories.
///
/// # Errors
///
/// Returns [`AiError::InvalidConfiguration`] when `path` is malformed,
/// missing, a symlink (when `require_no_symlink` is `true`), not a regular
/// executable file, world-writable, or located inside a world-writable parent
/// directory.
pub fn verify_executable_on_disk(
    path: &Path,
    require_no_symlink: bool,
) -> Result<PathBuf, AiError> {
    validate_clean_absolute_path(path, "executable")?;

    let link_meta = fs::symlink_metadata(path).map_err(|_| {
        AiError::InvalidConfiguration("AI harness executable does not exist on disk".to_owned())
    })?;
    if link_meta.file_type().is_symlink() && require_no_symlink {
        return Err(AiError::InvalidConfiguration(
            "AI harness updater executable must not be a symlink".to_owned(),
        ));
    }

    let target_meta = if link_meta.file_type().is_symlink() {
        fs::metadata(path).map_err(|_| {
            AiError::InvalidConfiguration(
                "AI harness executable symlink target is missing".to_owned(),
            )
        })?
    } else {
        link_meta
    };

    if !target_meta.is_file() {
        return Err(AiError::InvalidConfiguration(
            "AI harness executable path is not a regular file".to_owned(),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = target_meta.permissions().mode();
        if (mode & 0o111) == 0 {
            return Err(AiError::InvalidConfiguration(
                "AI harness executable is not marked executable".to_owned(),
            ));
        }
        if (mode & 0o002) != 0 {
            return Err(AiError::InvalidConfiguration(
                "AI harness executable must not be world-writable".to_owned(),
            ));
        }
        if let Some(parent) = path.parent() {
            let parent_meta = fs::metadata(parent).map_err(|_| {
                AiError::InvalidConfiguration(
                    "AI harness executable parent directory is inaccessible".to_owned(),
                )
            })?;
            let parent_mode = parent_meta.permissions().mode();
            if (parent_mode & 0o002) != 0 {
                return Err(AiError::InvalidConfiguration(
                    "AI harness executable parent directory must not be world-writable".to_owned(),
                ));
            }
        }
    }

    Ok(path.to_path_buf())
}

/// Computes the 64-character lowercase hex SHA-256 digest of a regular,
/// non-symlink file bounded by `max_bytes`.
///
/// # Errors
///
/// Returns [`AiError::InvalidConfiguration`] if `path` is missing, a symlink,
/// not a regular file, exceeds `max_bytes`, or cannot be read.
pub fn sha256_file_bounded(path: &Path, max_bytes: u64) -> Result<String, AiError> {
    let meta = fs::symlink_metadata(path).map_err(|_| {
        AiError::InvalidConfiguration("failed to stat file for SHA-256 verification".to_owned())
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(AiError::InvalidConfiguration(
            "SHA-256 verification requires a regular non-symlink file".to_owned(),
        ));
    }
    if meta.len() > max_bytes {
        return Err(AiError::InvalidConfiguration(
            "file exceeds maximum byte budget for SHA-256 verification".to_owned(),
        ));
    }
    let mut file = File::open(path).map_err(|_| {
        AiError::InvalidConfiguration("failed to open file for SHA-256 verification".to_owned())
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 8192];
    let mut total = 0_u64;
    loop {
        let count = file.read(&mut buffer).map_err(|_| {
            AiError::InvalidConfiguration("failed to read file for SHA-256 verification".to_owned())
        })?;
        if count == 0 {
            break;
        }
        total = total.saturating_add(count as u64);
        if total > max_bytes {
            return Err(AiError::InvalidConfiguration(
                "file grew beyond maximum byte budget during SHA-256 verification".to_owned(),
            ));
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Computes a lowercase 64-character hex SHA-256 digest of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Classifies the verified [`AiHarnessInstallOrigin`] of an executable on disk.
///
/// Fails closed to [`AiHarnessInstallOrigin::Unknown`] whenever the path is
/// absent or its origin cannot be verified cleanly. Wrapper scripts (`#!`),
/// unrecognized symlinks, and OS package manager paths never return a
/// self-updatable origin.
pub fn detect_install_origin(
    executable: &Path,
    override_origin: Option<AiHarnessInstallOrigin>,
) -> AiHarnessInstallOrigin {
    if let Some(origin) = override_origin {
        return origin;
    }
    let Ok(link_meta) = fs::symlink_metadata(executable) else {
        return AiHarnessInstallOrigin::Unknown;
    };

    let normalized = executable.to_string_lossy().replace('\\', "/");
    let resolved_str = fs::canonicalize(executable)
        .ok()
        .map(|resolved| resolved.to_string_lossy().replace('\\', "/"));

    let path_has = |needle: &str| {
        normalized.contains(needle)
            || resolved_str
                .as_deref()
                .is_some_and(|resolved| resolved.contains(needle))
    };

    if path_has("/node_modules/") {
        return AiHarnessInstallOrigin::Npm;
    }
    if path_has("/mise/installs/") {
        return AiHarnessInstallOrigin::Mise;
    }

    let system_prefixes = [
        "/usr/bin/",
        "/usr/sbin/",
        "/bin/",
        "/sbin/",
        "/opt/homebrew/",
        "/usr/local/Cellar/",
        "/nix/store/",
        "/snap/",
    ];
    if system_prefixes.iter().any(|prefix| {
        normalized.starts_with(prefix)
            || resolved_str
                .as_deref()
                .is_some_and(|resolved| resolved.starts_with(prefix))
    }) {
        return AiHarnessInstallOrigin::SystemPackageManager;
    }

    if link_meta.file_type().is_symlink() {
        return AiHarnessInstallOrigin::WrapperScript;
    }

    if !link_meta.is_file() {
        return AiHarnessInstallOrigin::Unknown;
    }

    let mut header = [0_u8; 4];
    let Ok(mut file) = File::open(executable) else {
        return AiHarnessInstallOrigin::Unknown;
    };
    let Ok(read_len) = file.read(&mut header) else {
        return AiHarnessInstallOrigin::Unknown;
    };

    if read_len >= 2 && &header[..2] == b"#!" {
        return AiHarnessInstallOrigin::WrapperScript;
    }
    if is_native_binary_magic(&header[..read_len]) {
        return AiHarnessInstallOrigin::NativeInstaller;
    }

    AiHarnessInstallOrigin::Unknown
}

fn is_native_binary_magic(header: &[u8]) -> bool {
    if header.len() >= 4 {
        // ELF (\x7fELF) or Mach-O 32/64/fat magic values.
        if header == [0x7F, b'E', b'L', b'F']
            || matches!(
                header,
                [0xFE, 0xED, 0xFA, 0xCE]
                    | [0xFE, 0xED, 0xFA, 0xCF]
                    | [0xCE, 0xFA, 0xED, 0xFE]
                    | [0xCF, 0xFA, 0xED, 0xFE]
                    | [0xCA, 0xFE, 0xBA, 0xBE]
            )
        {
            return true;
        }
    }
    // Windows PE/COFF MZ header.
    header.len() >= 2 && header[0] == b'M' && header[1] == b'Z'
}

/// Sanitizes raw terminal output for [`graphql_orm_ai::AiHarnessAuthInteraction::Terminal`]:
///
/// 1. Strips ANSI CSI (`ESC[...`), OSC (`ESC]...BEL` / `ESC]...ESC\`), and
///    single-byte escape sequences.
/// 2. Removes carriage returns (`\r`), NUL bytes, and all control or Unicode
///    bidi/format characters other than `\n` and `\t`.
/// 3. Truncates cleanly on a UTF-8 character boundary to at most
///    `min(max_bytes, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES)` bytes, retaining
///    the most recent tail.
///
/// Returns `(sanitized, truncated)`.
pub fn sanitize_terminal_excerpt(raw: &str, max_bytes: usize) -> (String, bool) {
    let stripped = strip_ansi_sequences(raw);
    let mut cleaned = String::with_capacity(stripped.len());
    for ch in stripped.chars() {
        if matches!(ch, '\n' | '\t') || !is_control_or_format(ch) {
            cleaned.push(ch);
        }
    }

    let limit = max_bytes.min(MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES);
    if cleaned.len() <= limit {
        return (cleaned, false);
    }

    // Retain the tail of the terminal output on a valid UTF-8 char boundary.
    let mut start = cleaned.len().saturating_sub(limit);
    while start < cleaned.len() && !cleaned.is_char_boundary(start) {
        start += 1;
    }
    (cleaned[start..].to_owned(), true)
}

fn strip_ansi_sequences(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                // CSI sequence: ESC [ <params/intermediates> <final byte 0x40..=0x7E>
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                // OSC sequence: ESC ] ... BEL or ESC \
                chars.next();
                while let Some(next) = chars.next() {
                    if next == '\x07' {
                        break;
                    }
                    if next == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                // Skip one-character ESC sequence.
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// Returns whether `ch` is an ASCII/Unicode control or bidi/format character
/// disallowed in harness control-plane strings.
pub(crate) fn is_control_or_format(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch as u32,
            0x00AD
                | 0x0600..=0x0605
                | 0x061C
                | 0x06DD
                | 0x070F
                | 0x0890..=0x0891
                | 0x08E2
                | 0x180E
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x2064
                | 0x2066..=0x206F
                | 0xFEFF
                | 0xFFF9..=0xFFFB
                | 0x110BD
                | 0x110CD
                | 0x13430..=0x1343F
                | 0x1BCA0..=0x1BCA3
                | 0x1D173..=0x1D17A
                | 0xE0001
                | 0xE0020..=0xE007F
        )
}

/// Computes a non-secret 64-character lowercase hex SHA-256 fingerprint over
/// bounded, non-symlink credential files inside an isolated profile directory.
///
/// Returns `None` when none of the candidate files exist. Never returns or logs
/// raw credential bytes.
pub(crate) fn compute_profile_credential_fingerprint(
    profile_dir: &Path,
    candidate_files: &[&str],
    max_file_bytes: u64,
) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai-harnesses:credential-fingerprint:v1\0");
    let mut found_any = false;
    for relative in candidate_files {
        let path = profile_dir.join(relative);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > max_file_bytes {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        if bytes.len() as u64 > max_file_bytes {
            continue;
        }
        hasher.update(relative.as_bytes());
        hasher.update([0_u8]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        found_any = true;
    }
    found_any.then(|| hex::encode(hasher.finalize()))
}

/// Reads a bounded, non-symlink regular file inside `profile_dir` as UTF-8.
///
/// Refuses symlinks, directories, non-regular files, and files exceeding
/// `max_bytes`.
pub(crate) fn read_bounded_profile_file(
    profile_dir: &Path,
    relative_name: &str,
    max_bytes: u64,
) -> Result<Option<String>, AiError> {
    if relative_name.contains('/') || relative_name.contains('\\') || relative_name.contains("..") {
        return Err(AiError::InvalidConfiguration(
            "profile file name must not traverse directories".to_owned(),
        ));
    }
    let path = profile_dir.join(relative_name);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(AiError::InvalidConfiguration(
                "failed to inspect harness profile metadata file".to_owned(),
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > max_bytes {
        return Err(AiError::InvalidConfiguration(
            "harness profile metadata file must be a bounded regular non-symlink file".to_owned(),
        ));
    }
    let bytes = fs::read(&path).map_err(|_| {
        AiError::InvalidConfiguration("failed to read harness profile metadata file".to_owned())
    })?;
    if bytes.len() as u64 > max_bytes {
        return Err(AiError::InvalidConfiguration(
            "harness profile metadata file exceeds byte limit".to_owned(),
        ));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        AiError::InvalidConfiguration("harness profile metadata file is not valid UTF-8".to_owned())
    })?;
    Ok(Some(text))
}

/// Writes external credential/account metadata inside an isolated profile
/// directory with owner-only (`0o600`) permissions on Unix.
///
/// Refuses symlinks so writes cannot follow an attacker-placed link outside
/// the isolated profile directory.
pub(crate) fn write_isolated_profile_file(
    profile_dir: &Path,
    relative_name: &str,
    content: &[u8],
) -> Result<(), AiError> {
    if relative_name.contains('/') || relative_name.contains('\\') || relative_name.contains("..") {
        return Err(AiError::InvalidConfiguration(
            "profile file name must not traverse directories".to_owned(),
        ));
    }
    if let Ok(dir_meta) = fs::symlink_metadata(profile_dir) {
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err(AiError::InvalidConfiguration(
                "harness profile_dir must be a real non-symlink directory".to_owned(),
            ));
        }
    } else {
        fs::create_dir_all(profile_dir).map_err(|_| {
            AiError::InvalidConfiguration("failed to create harness profile_dir".to_owned())
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(profile_dir, fs::Permissions::from_mode(0o700));
        }
    }

    let path = profile_dir.join(relative_name);
    if let Ok(meta) = fs::symlink_metadata(&path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(AiError::InvalidConfiguration(
            "refusing to write harness credentials through a symlink or non-file".to_owned(),
        ));
    }

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| {
                AiError::InvalidConfiguration("failed to open harness profile file".to_owned())
            })?;
        file.write_all(content).map_err(|_| {
            AiError::InvalidConfiguration("failed to write harness profile file".to_owned())
        })?;
        file.sync_all().map_err(|_| {
            AiError::InvalidConfiguration("failed to flush harness profile file".to_owned())
        })?;
    }

    #[cfg(not(unix))]
    {
        fs::write(&path, content).map_err(|_| {
            AiError::InvalidConfiguration("failed to write harness profile file".to_owned())
        })?;
    }

    Ok(())
}

/// Removes one external credential file inside an isolated profile directory if
/// it exists as a regular non-symlink file.
pub(crate) fn remove_isolated_profile_file(
    profile_dir: &Path,
    relative_name: &str,
) -> Result<(), AiError> {
    if relative_name.contains('/') || relative_name.contains('\\') || relative_name.contains("..") {
        return Err(AiError::InvalidConfiguration(
            "profile file name must not traverse directories".to_owned(),
        ));
    }
    let path = profile_dir.join(relative_name);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            return Err(AiError::InvalidConfiguration(
                "failed to stat harness profile file during sign-out".to_owned(),
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(AiError::InvalidConfiguration(
            "refusing to delete symlink or non-file during harness sign-out".to_owned(),
        ));
    }
    fs::remove_file(&path).map_err(|_| {
        AiError::InvalidConfiguration("failed to remove harness credential file".to_owned())
    })?;
    Ok(())
}
