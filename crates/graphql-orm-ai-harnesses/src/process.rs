//! Hardened shell-free subprocess execution, executable verification, install
//! origin detection, terminal excerpt sanitization, and `O_NOFOLLOW` bounded
//! file-reading helpers.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessInstallOrigin, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES,
    validate_harness_environment_entry,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::config::validate_clean_absolute_path;

/// Direct, shell-free subprocess execution request.
///
/// Its [`std::fmt::Debug`] implementation prints only the sorted environment
/// variable keys (`env_keys`) and never prints environment variable values, so
/// custom [`AiHarnessCommandRunner`] implementations logging `{request:?}`
/// cannot leak forwarded proxy credentials or tokens.
#[derive(Clone, PartialEq, Eq)]
pub struct AiHarnessCommandRequest {
    /// Clean absolute path to the executable (never invoked via a shell).
    pub executable: PathBuf,
    /// Fixed argument vector passed directly to `exec`.
    pub args: Vec<String>,
    /// Minimal explicit environment map (inherited process env is cleared).
    pub env: BTreeMap<String, String>,
    /// Optional explicit working directory. When `None`,
    /// [`TokioHarnessCommandRunner`] creates a fresh ephemeral empty directory
    /// so the child never inherits the host server's working directory.
    pub current_dir: Option<PathBuf>,
    /// Hard wall-clock timeout before the child process group is terminated.
    pub timeout: Duration,
    /// Maximum UTF-8 bytes retained from stdout.
    pub maximum_stdout_bytes: usize,
    /// Maximum UTF-8 bytes retained from stderr.
    pub maximum_stderr_bytes: usize,
}

impl std::fmt::Debug for AiHarnessCommandRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        formatter
            .debug_struct("AiHarnessCommandRequest")
            .field("executable", &self.executable)
            .field("args", &self.args)
            .field("env_keys", &env_keys)
            .field("current_dir", &self.current_dir)
            .field("timeout", &self.timeout)
            .field("maximum_stdout_bytes", &self.maximum_stdout_bytes)
            .field("maximum_stderr_bytes", &self.maximum_stderr_bytes)
            .finish()
    }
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
/// Security properties:
/// - Always clears inherited environment variables (`env_clear()`).
/// - Always runs inside an isolated empty temporary directory when
///   `request.current_dir` is `None`, never inheriting the server process's
///   working directory.
/// - Detaches stdin (`Stdio::null()`), bounds stdout/stderr reads, and spawns
///   each child in its own Unix process group (`process_group(0)`).
/// - On timeout, kills the entire child process group (reaping grandchildren)
///   before waiting for exit.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokioHarnessCommandRunner;

#[async_trait]
impl AiHarnessCommandRunner for TokioHarnessCommandRunner {
    async fn run(
        &self,
        request: AiHarnessCommandRequest,
    ) -> Result<AiHarnessCommandOutput, AiError> {
        validate_clean_absolute_path(&request.executable, "command executable")?;
        for (key, value) in &request.env {
            validate_harness_environment_entry(key, value)?;
        }

        // Never let a child inherit the server process's working directory.
        let ephemeral_dir = if let Some(dir) = &request.current_dir {
            validate_clean_absolute_path(dir, "command current_dir")?;
            None
        } else {
            let temp = tempfile::Builder::new()
                .prefix("gorm-harness-wd-")
                .tempdir()
                .map_err(|_| {
                    AiError::InvalidConfiguration(
                        "failed to create isolated working directory for harness command"
                            .to_owned(),
                    )
                })?;
            Some(temp)
        };
        let working_dir: &Path = match (&request.current_dir, &ephemeral_dir) {
            (Some(dir), _) => dir.as_path(),
            (None, Some(temp)) => temp.path(),
            (None, None) => unreachable!(),
        };

        let mut command = Command::new(&request.executable);
        command
            .args(&request.args)
            .env_clear()
            .envs(&request.env)
            .current_dir(working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // Place the child in its own process group so timeout termination can
        // kill the entire subtree (grandchild processes included) safely.
        #[cfg(unix)]
        command.process_group(0);

        let mut child = command.spawn().map_err(|_| {
            AiError::InvalidConfiguration("failed to spawn AI harness executable".to_owned())
        })?;
        let mut pg_guard = ProcessGroupDropGuard::new(child.id());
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
            Ok(result) => {
                pg_guard.disarm();
                result
            }
            Err(_) => {
                pg_guard.kill_group_now();
                let _ = child.kill().await;
                let _ = child.wait().await;
                pg_guard.disarm();
                Err(AiError::ProviderFailed)
            }
        }
    }
}

/// RAII guard that terminates the child's entire Unix process group on drop
/// (covering async future cancellation as well as timeouts) without `unsafe`.
struct ProcessGroupDropGuard {
    pgid: Option<u32>,
    disarmed: bool,
}

impl ProcessGroupDropGuard {
    const fn new(pgid: Option<u32>) -> Self {
        Self {
            pgid,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }

    fn kill_group_now(&mut self) {
        if self.disarmed {
            return;
        }
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            send_sigkill_to_process_group(pgid);
        }
    }
}

impl Drop for ProcessGroupDropGuard {
    fn drop(&mut self) {
        self.kill_group_now();
    }
}

#[cfg(unix)]
fn send_sigkill_to_process_group(pgid: u32) {
    let target = format!("-{pgid}");
    for kill_bin in ["/bin/kill", "/usr/bin/kill"] {
        if Path::new(kill_bin).is_file() {
            let _ = std::process::Command::new(kill_bin)
                .args(["-KILL", "--", &target])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            break;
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

/// Atomically opens a regular, non-symlink file using `O_NOFOLLOW | O_NONBLOCK`
/// on Unix and verifies via FD metadata (`fstat`) that it is a regular file not
/// exceeding `max_bytes`.
///
/// Using `O_NONBLOCK` prevents an attacker-swapped FIFO from hanging `open()`;
/// `fstat` immediately rejects non-regular files (FIFOs, sockets, devices,
/// directories), and `O_NOFOLLOW` eliminates final-component symlink TOCTOU
/// races.
///
/// # Errors
///
/// Returns [`AiError::NotFound`] if the file does not exist, or
/// [`AiError::InvalidConfiguration`] if the path is a symlink, FIFO, or other
/// non-regular file, exceeds `max_bytes`, or cannot be opened.
pub(crate) fn open_regular_file_nofollow(path: &Path, max_bytes: u64) -> Result<File, AiError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }

    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(AiError::NotFound);
        }
        Err(_) => {
            return Err(AiError::InvalidConfiguration(
                "file could not be opened as a regular non-symlink file".to_owned(),
            ));
        }
    };

    #[cfg(not(unix))]
    {
        if let Ok(link_meta) = fs::symlink_metadata(path)
            && link_meta.file_type().is_symlink()
        {
            return Err(AiError::InvalidConfiguration(
                "refusing to read symlinked file".to_owned(),
            ));
        }
    }

    let meta = file.metadata().map_err(|_| {
        AiError::InvalidConfiguration("failed to stat opened file descriptor".to_owned())
    })?;
    if !meta.is_file() {
        return Err(AiError::InvalidConfiguration(
            "expected a regular file".to_owned(),
        ));
    }
    if meta.len() > max_bytes {
        return Err(AiError::InvalidConfiguration(
            "file exceeds maximum byte budget".to_owned(),
        ));
    }
    Ok(file)
}

/// Verifies on disk that `path` is a clean absolute path to an executable
/// regular file that is not world-writable, does not reside in a world-writable
/// parent directory, and has no non-sticky world-writable ancestor directories.
///
/// When `require_no_symlink` is `true` (mandatory for reviewed updater
/// executables), symlinks are refused outright. When `require_no_symlink` is
/// `false`, both the configured path's directory chain and the canonicalized
/// target's file and directory chain are verified.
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
/// executable file, world-writable, or located inside a world-writable
/// directory or non-sticky world-writable ancestor.
pub fn verify_executable_on_disk(
    path: &Path,
    require_no_symlink: bool,
) -> Result<PathBuf, AiError> {
    validate_clean_absolute_path(path, "executable")?;

    let link_meta = fs::symlink_metadata(path).map_err(|_| {
        AiError::InvalidConfiguration("AI harness executable does not exist on disk".to_owned())
    })?;
    let is_symlink = link_meta.file_type().is_symlink();
    if is_symlink && require_no_symlink {
        return Err(AiError::InvalidConfiguration(
            "AI harness updater executable must not be a symlink".to_owned(),
        ));
    }

    let target_path = if is_symlink {
        fs::canonicalize(path).map_err(|_| {
            AiError::InvalidConfiguration(
                "AI harness executable symlink target is missing".to_owned(),
            )
        })?
    } else {
        path.to_path_buf()
    };

    let target_meta = fs::symlink_metadata(&target_path).map_err(|_| {
        AiError::InvalidConfiguration("AI harness executable target is inaccessible".to_owned())
    })?;

    if target_meta.file_type().is_symlink() || !target_meta.is_file() {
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
        verify_directory_chain_not_world_writable(path)?;
        if is_symlink {
            verify_directory_chain_not_world_writable(&target_path)?;
        }
    }

    Ok(path.to_path_buf())
}

#[cfg(unix)]
fn verify_directory_chain_not_world_writable(file_path: &Path) -> Result<(), AiError> {
    use std::os::unix::fs::PermissionsExt;
    let Some(immediate_parent) = file_path.parent() else {
        return Err(AiError::InvalidConfiguration(
            "AI harness executable has no parent directory".to_owned(),
        ));
    };
    let parent_meta = fs::metadata(immediate_parent).map_err(|_| {
        AiError::InvalidConfiguration(
            "AI harness executable parent directory is inaccessible".to_owned(),
        )
    })?;
    if (parent_meta.permissions().mode() & 0o002) != 0 {
        return Err(AiError::InvalidConfiguration(
            "AI harness executable parent directory must not be world-writable".to_owned(),
        ));
    }
    // Check ancestors above the immediate parent: allow sticky system temp
    // roots (e.g. /tmp 0o1777) while refusing any non-sticky world-writable dir.
    for ancestor in immediate_parent.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        let meta = fs::metadata(ancestor).map_err(|_| {
            AiError::InvalidConfiguration(
                "AI harness executable ancestor directory is inaccessible".to_owned(),
            )
        })?;
        let mode = meta.permissions().mode();
        let world_writable = (mode & 0o002) != 0;
        let sticky = (mode & 0o1000) != 0;
        if world_writable && !sticky {
            return Err(AiError::InvalidConfiguration(
                "AI harness executable ancestor directory must not be world-writable".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Computes the 64-character lowercase hex SHA-256 digest of a regular,
/// non-symlink file opened atomically with `O_NOFOLLOW` and bounded by
/// `max_bytes`.
///
/// # Errors
///
/// Returns [`AiError::InvalidConfiguration`] if `path` is missing, a symlink,
/// not a regular file, exceeds `max_bytes`, or cannot be read.
pub fn sha256_file_bounded(path: &Path, max_bytes: u64) -> Result<String, AiError> {
    let mut file = open_regular_file_nofollow(path, max_bytes).map_err(|_| {
        AiError::InvalidConfiguration(
            "SHA-256 verification requires a bounded regular non-symlink file".to_owned(),
        )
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
    let Ok(mut file) = open_regular_file_nofollow(executable, u64::MAX) else {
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
/// 2. Removes carriage returns (`\r`), NUL bytes, Unicode line/paragraph
///    separators (`U+2028`, `U+2029`), and all control or Unicode bidi/format
///    characters other than `\n` and `\t`.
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

/// Returns whether `ch` is an ASCII/Unicode control, bidi/format, or Unicode
/// line/paragraph separator (`U+2028`, `U+2029`) character disallowed in
/// harness control-plane strings.
///
/// Mirrors `graphql-orm-ai`'s harness text validation rules (including #1086's
/// `U+2028`/`U+2029` rejection); can delegate directly once `graphql-orm-ai`
/// exports a shared public helper.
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
                | 0x2028..=0x202E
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
/// bounded, non-symlink credential files inside an isolated profile directory
/// opened atomically with `O_NOFOLLOW`.
///
/// Returns `None` when none of the candidate files exist. Never writes to the
/// profile directory and never returns or logs raw credential bytes.
pub(crate) fn compute_profile_credential_fingerprint(
    profile_dir: &Path,
    candidate_files: &[&str],
    max_file_bytes: u64,
) -> Option<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai-harnesses:credential-fingerprint:v1\0");
    let mut found_any = false;
    for relative in candidate_files {
        if relative.contains('/') || relative.contains('\\') || relative.contains("..") {
            continue;
        }
        let path = profile_dir.join(relative);
        let Ok(file) = open_regular_file_nofollow(&path, max_file_bytes) else {
            continue;
        };
        let mut bytes = Vec::new();
        let Ok(_) = file
            .take(max_file_bytes.saturating_add(1))
            .read_to_end(&mut bytes)
        else {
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

/// Reads a bounded, non-symlink regular file inside `profile_dir` as UTF-8
/// using `O_NOFOLLOW`.
///
/// Refuses symlinks, directories, non-regular files, and files exceeding
/// `max_bytes`. Strictly read-only.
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
    let file = match open_regular_file_nofollow(&path, max_bytes) {
        Ok(file) => file,
        Err(AiError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| {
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

#[cfg(test)]
mod debug_tests {
    use super::AiHarnessCommandRequest;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn command_request_debug_redacts_environment_values() {
        let mut env = BTreeMap::new();
        env.insert(
            "HTTPS_PROXY".to_owned(),
            "http://user:s3cr3t@proxy.local".to_owned(),
        );
        env.insert("CUSTOM_TOKEN".to_owned(), "tok_secret_value_123".to_owned());
        let request = AiHarnessCommandRequest {
            executable: PathBuf::from("/usr/bin/env"),
            args: vec!["--version".to_owned()],
            env,
            current_dir: None,
            timeout: Duration::from_secs(5),
            maximum_stdout_bytes: 1024,
            maximum_stderr_bytes: 1024,
        };
        let rendered = format!("{request:?}");
        assert!(
            rendered.contains("HTTPS_PROXY") && rendered.contains("CUSTOM_TOKEN"),
            "Debug output should list environment keys: {rendered}"
        );
        assert!(
            !rendered.contains("s3cr3t")
                && !rendered.contains("proxy.local")
                && !rendered.contains("tok_secret_value_123"),
            "Debug output must never print environment values: {rendered}"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::open_regular_file_nofollow;
    use graphql_orm_ai::AiError;
    use std::sync::mpsc;
    use std::time::Duration;

    /// R3-N1 regression test: directly exercises `open_regular_file_nofollow`
    /// on a Unix FIFO (bypassing the transcript directory walker) under a
    /// strict timeout to prove `O_NONBLOCK` + `fstat` rejects FIFOs without
    /// hanging `open()`.
    #[test]
    fn open_regular_file_nofollow_rejects_fifo_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo_path = dir.path().join("direct-fifo.jsonl");
        let status = std::process::Command::new("/usr/bin/mkfifo")
            .arg(&fifo_path)
            .status()
            .or_else(|_| {
                std::process::Command::new("/bin/mkfifo")
                    .arg(&fifo_path)
                    .status()
            })
            .expect("invoke mkfifo");
        assert!(status.success(), "mkfifo failed");

        let (tx, rx) = mpsc::channel();
        let path_for_thread = fifo_path.clone();
        std::thread::spawn(move || {
            let result = open_regular_file_nofollow(&path_for_thread, 4096);
            let _ = tx.send(result);
        });

        let result = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("open_regular_file_nofollow must not block on a FIFO");
        assert!(
            matches!(result, Err(AiError::InvalidConfiguration(_))),
            "FIFO must be rejected as non-regular file"
        );
    }

    #[tokio::test]
    async fn runner_rejects_dangerous_process_injection_environment_variables() {
        use super::{AiHarnessCommandRequest, AiHarnessCommandRunner, TokioHarnessCommandRunner};
        use std::collections::BTreeMap;
        use std::path::PathBuf;

        let executable = if PathBuf::from("/usr/bin/true").is_file() {
            PathBuf::from("/usr/bin/true")
        } else {
            PathBuf::from("/bin/true")
        };
        let mut env = BTreeMap::new();
        env.insert("LD_PRELOAD".to_owned(), "/tmp/nonexistent.so".to_owned());
        let request = AiHarnessCommandRequest {
            executable,
            args: Vec::new(),
            env,
            current_dir: None,
            timeout: Duration::from_secs(5),
            maximum_stdout_bytes: 1024,
            maximum_stderr_bytes: 1024,
        };
        let result = TokioHarnessCommandRunner.run(request).await;
        assert!(
            matches!(result, Err(AiError::InvalidConfiguration(_))),
            "TokioHarnessCommandRunner must reject LD_PRELOAD in request.env: {result:?}"
        );
    }

    #[tokio::test]
    async fn runner_clears_host_environment_by_default_and_forwards_only_allowlisted_vars() {
        use super::{AiHarnessCommandRequest, AiHarnessCommandRunner, TokioHarnessCommandRunner};
        use crate::config::AiHarnessInstanceConfig;
        use crate::drivers::isolated_env;
        use graphql_orm_ai::{AiHarnessDriverKind, AiHarnessInstanceId};
        use std::path::PathBuf;

        let env_bin = if PathBuf::from("/usr/bin/env").is_file() {
            PathBuf::from("/usr/bin/env")
        } else {
            PathBuf::from("/bin/env")
        };

        // Pick a real safe host environment variable that is present in the
        // current process (e.g. PATH) and distinct from NO_COLOR/CI.
        let (allowlisted_key, allowlisted_val) = std::env::vars()
            .find(|(k, v)| {
                k != "NO_COLOR"
                    && k != "CI"
                    && k != "CODEX_HOME"
                    && !v.is_empty()
                    && graphql_orm_ai::validate_harness_environment_entry(k, v).is_ok()
            })
            .expect("test process should have at least one valid host environment variable");
        let withheld_key = std::env::vars()
            .find(|(k, _)| {
                k != &allowlisted_key && k != "NO_COLOR" && k != "CI" && k != "CODEX_HOME"
            })
            .map(|(k, _)| k);

        // 1. Default instance config has an empty allowlist: child sees only
        // NO_COLOR=1 and CI=1, never the ambient host variable.
        let default_config = AiHarnessInstanceConfig::new(
            AiHarnessInstanceId::new("env-default").expect("id"),
            AiHarnessDriverKind::codex(),
            "Env Default",
        )
        .expect("config");
        let default_env = isolated_env("CODEX_HOME", &default_config).expect("isolated env");
        assert!(!default_env.contains_key(&allowlisted_key));
        let default_output = TokioHarnessCommandRunner
            .run(AiHarnessCommandRequest {
                executable: env_bin.clone(),
                args: Vec::new(),
                env: default_env,
                current_dir: None,
                timeout: Duration::from_secs(5),
                maximum_stdout_bytes: 64 * 1024,
                maximum_stderr_bytes: 4 * 1024,
            })
            .await
            .expect("env subprocess should run");
        assert!(default_output.success);
        let default_lines: Vec<&str> = default_output.stdout.lines().collect();
        assert!(
            !default_lines
                .iter()
                .any(|line| line.starts_with(&format!("{allowlisted_key}="))),
            "default empty allowlist must not inherit {allowlisted_key}: {:?}",
            default_lines
        );
        assert!(default_lines.contains(&"NO_COLOR=1"));
        assert!(default_lines.contains(&"CI=1"));

        // 2. Opt-in instance config forwards only the explicitly allowlisted
        // host variable while still withholding other host variables.
        let opted_in_config = default_config
            .with_environment_allowlist([allowlisted_key.as_str()])
            .expect("allowlist should validate");
        let opted_in_env = isolated_env("CODEX_HOME", &opted_in_config).expect("isolated env");
        assert_eq!(opted_in_env.get(&allowlisted_key), Some(&allowlisted_val));
        let opted_in_output = TokioHarnessCommandRunner
            .run(AiHarnessCommandRequest {
                executable: env_bin,
                args: Vec::new(),
                env: opted_in_env,
                current_dir: None,
                timeout: Duration::from_secs(5),
                maximum_stdout_bytes: 64 * 1024,
                maximum_stderr_bytes: 4 * 1024,
            })
            .await
            .expect("env subprocess should run");
        assert!(opted_in_output.success);
        let opted_in_lines: Vec<&str> = opted_in_output.stdout.lines().collect();
        assert!(
            opted_in_lines
                .iter()
                .any(|line| *line == format!("{allowlisted_key}={allowlisted_val}")),
            "allowlisted variable must reach child process: {:?}",
            opted_in_lines
        );
        if let Some(withheld) = withheld_key {
            assert!(
                !opted_in_lines
                    .iter()
                    .any(|line| line.starts_with(&format!("{withheld}="))),
                "non-allowlisted host variable {withheld} must stay withheld: {:?}",
                opted_in_lines
            );
        }
    }
}
