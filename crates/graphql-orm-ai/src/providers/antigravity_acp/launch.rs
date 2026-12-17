//! Official executable verification, minimal sanitized child environment,
//! nonblocking exclusive OS-user leasing, process-group reaping, and private
//! production launcher for Antigravity ACP.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use super::registration::{
    AiAntigravityAcpRegistration, AiAntigravityAcpReleaseManifestEntry,
    OFFICIAL_EXECUTABLE_BASENAME, REVIEWED_OFFICIAL_RELEASES, is_mutable_or_temp_path,
    validate_clean_absolute_path,
};
use crate::providers::acp::AcpWireTransport;
use crate::{AiProviderFailureCategory as Failure, AiProviderLaunchRefusal, ProviderError};

/// Maximum official binary size hashed before probing (512 MiB).
const MAX_EXECUTABLE_HASH_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum `--version` stdout bytes accepted during verification.
const MAX_VERSION_STDOUT_BYTES: usize = 128;
/// Bounded timeout for `--version` verification probes.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum stderr bytes drained and discarded per process before failing closed.
#[cfg_attr(not(test), allow(dead_code, reason = "used by bounded stderr drainer"))]
pub(crate) const MAX_STDERR_DRAIN_BYTES: usize = 64 * 1024;

/// Strictly minimal reviewed OS environment keys allowed across `env_clear()`.
const MINIMAL_REVIEWED_ENV_KEYS: &[&str] = &["LANG", "LC_ALL", "TZ"];

/// Reviewed target host platforms for official `antigravity-acp` binaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AiAntigravityAcpPlatform {
    /// Linux x86_64.
    LinuxX86_64,
    /// Linux aarch64.
    LinuxAarch64,
    /// macOS Apple Silicon (aarch64).
    MacosAarch64,
    /// macOS x86_64.
    MacosX86_64,
}

impl AiAntigravityAcpPlatform {
    /// Returns the compiled host platform, or `None` on unsupported operating
    /// systems or architectures.
    #[must_use]
    pub const fn current() -> Option<Self> {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            Some(Self::LinuxX86_64)
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            Some(Self::LinuxAarch64)
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            Some(Self::MacosAarch64)
        }
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        {
            Some(Self::MacosX86_64)
        }
        #[cfg(not(any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "aarch64"),
            all(target_os = "macos", target_arch = "x86_64"),
        )))]
        {
            None
        }
    }

    /// Stable machine identifier used in manifests and registration fingerprints.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "linux-x86_64",
            Self::LinuxAarch64 => "linux-aarch64",
            Self::MacosAarch64 => "macos-aarch64",
            Self::MacosX86_64 => "macos-x86_64",
        }
    }
}

/// Validates and builds the strictly minimal child environment applied after
/// `Command::env_clear()` for both `--version` probes and ACP launches.
///
/// Rejects overrides, API keys, ADC, auth/token/credential vars, proxy vars,
/// dynamic-linker/interpreter injection, `PATH`, `HOME`, and alternate homes.
/// Never echoes variable names or values into error messages.
pub(crate) fn build_minimal_child_environment(
    trusted_values: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ProviderError> {
    let mut env = BTreeMap::new();
    for (key, value) in trusted_values {
        if !MINIMAL_REVIEWED_ENV_KEYS.contains(&key.as_str()) {
            return Err(ProviderError::InvalidConfiguration(
                "disallowed antigravity-acp environment variable".to_owned(),
            ));
        }
        if value.is_empty()
            || value.len() > 128
            || value.chars().any(char::is_control)
            || value.contains('/')
            || value.contains('\\')
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid antigravity-acp environment value".to_owned(),
            ));
        }
        env.insert(key.clone(), value.clone());
    }
    env.insert("NO_COLOR".to_owned(), "1".to_owned());
    Ok(env)
}

/// Verified on-disk executable inode identity captured before probing so any
/// swap between verification, `--version` probe, and spawn is detected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedExecutableImage {
    pub(crate) path: PathBuf,
    pub(crate) sha256: String,
    #[cfg(unix)]
    pub(crate) dev: u64,
    #[cfg(unix)]
    pub(crate) ino: u64,
}

/// Verifies an executable image on disk BEFORE running `--version` or spawning.
///
/// Checks:
/// 1. Reviewed manifest match and supported host OS/platform.
/// 2. Clean absolute path with exact basename `antigravity-acp`.
/// 3. Non-symlink regular executable file (no shebang `#!` scripts, no dirs/FIFOs).
/// 4. Safe owner and non-writable parent/ancestor directories.
/// 5. Bounded SHA-256 hash matches the exact reviewed manifest digest BEFORE
///    executing any subprocess.
pub(crate) fn verify_executable_before_probe(
    path: &Path,
    manifest: &AiAntigravityAcpReleaseManifestEntry,
    allow_temp_ancestors_for_test: bool,
) -> Result<VerifiedExecutableImage, ProviderError> {
    if AiAntigravityAcpPlatform::current() != Some(manifest.platform) {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported,
        ));
    }
    validate_clean_absolute_path(path, "executable_path")
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::IdentityMismatch))?;
    if path.file_name().and_then(|n| n.to_str()) != Some(OFFICIAL_EXECUTABLE_BASENAME) {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }
    if !allow_temp_ancestors_for_test && is_mutable_or_temp_path(path) {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }
    verify_ancestor_chain(path, allow_temp_ancestors_for_test)?;

    let link_meta = fs::symlink_metadata(path)
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    if link_meta.file_type().is_symlink() || !link_meta.file_type().is_file() {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }

    let mut file = File::open(path)
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    let fd_meta = file
        .metadata()
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    if !fd_meta.is_file() || fd_meta.len() == 0 || fd_meta.len() > MAX_EXECUTABLE_HASH_BYTES {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }

    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        if link_meta.dev() != fd_meta.dev() || link_meta.ino() != fd_meta.ino() {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        let mode = fd_meta.mode();
        // Require executable bit, forbid group/world write and setuid/setgid.
        if (mode & 0o111) == 0 || (mode & 0o022) != 0 || (mode & 0o6000) != 0 {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        verify_safe_unix_owner(fd_meta.uid())?;
        (fd_meta.dev(), fd_meta.ino())
    };

    // Hash the exact opened file descriptor BEFORE running --version, and
    // reject interpreted scripts (`#!`).
    let mut header = [0_u8; 2];
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        if read == 0 {
            break;
        }
        if total == 0 {
            if read >= 2 {
                header.copy_from_slice(&buf[..2]);
            } else {
                header[0] = buf[0];
            }
        } else if total == 1 {
            header[1] = buf[0];
        }
        total = total
            .checked_add(read as u64)
            .ok_or(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ))?;
        if total > MAX_EXECUTABLE_HASH_BYTES {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        hasher.update(&buf[..read]);
    }
    if header == *b"#!" {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }
    let sha256 = hex::encode(hasher.finalize());
    if sha256 != manifest.executable_sha256 {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }

    Ok(VerifiedExecutableImage {
        path: path.to_path_buf(),
        sha256,
        #[cfg(unix)]
        dev,
        #[cfg(unix)]
        ino,
    })
}

/// Re-verifies that the executable image on disk has not been swapped between
/// hash verification / `--version` probe and spawn.
pub(crate) fn reverify_executable_unchanged(
    verified: &VerifiedExecutableImage,
    manifest: &AiAntigravityAcpReleaseManifestEntry,
    allow_temp_ancestors_for_test: bool,
) -> Result<(), ProviderError> {
    let fresh =
        verify_executable_before_probe(&verified.path, manifest, allow_temp_ancestors_for_test)?;
    if fresh != *verified {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }
    Ok(())
}

/// Runs a bounded, cleared-environment `--version` probe on an already
/// hash-verified image and requires exact output equality with no suffix.
pub(crate) fn probe_verified_version_output(
    verified: &VerifiedExecutableImage,
    manifest: &AiAntigravityAcpReleaseManifestEntry,
    empty_cwd: &Path,
) -> Result<(), ProviderError> {
    let env = build_minimal_child_environment(&BTreeMap::new())?;
    let mut command = Command::new(&verified.path);
    command
        .arg("--version")
        .env_clear()
        .envs(env)
        .current_dir(empty_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = command
        .spawn()
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    let pid = child.id();
    let mut stdout = child.stdout.take().ok_or(ProviderError::LaunchRefused(
        AiProviderLaunchRefusal::ProbeFailed,
    ))?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout
            .by_ref()
            .take((MAX_VERSION_STDOUT_BYTES + 1) as u64)
            .read_to_end(&mut bytes);
        bytes
    });

    let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break None,
        }
    };
    if status.is_none() {
        kill_process_group(pid);
        let _ = child.kill();
    }
    let _ = child.wait();
    let bytes = reader
        .join()
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;

    if !status.is_some_and(|s| s.success()) {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::ProbeFailed,
        ));
    }
    if bytes.len() > MAX_VERSION_STDOUT_BYTES {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnreadable,
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::VersionUnreadable))?;
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if line != manifest.exact_version_output {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnreadable,
        ));
    }
    Ok(())
}

/// Terminates a child process group cleanly using `/bin/kill -KILL -- -<pgid>`.
pub(crate) fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        if pid == 0 {
            return;
        }
        let kill_bin = if Path::new("/bin/kill").exists() {
            "/bin/kill"
        } else {
            "/usr/bin/kill"
        };
        let _ = Command::new(kill_bin)
            .args(["-KILL", "--", &format!("-{pid}")])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

/// Drains stderr up to [`MAX_STDERR_DRAIN_BYTES`] without storing or logging
/// raw bytes; returns `Err(ProtocolFrameLimit)` if the peer floods stderr.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "bounded stderr drain utility for verified launches"
    )
)]
pub(crate) fn drain_stderr_bounded<R: Read>(
    mut reader: R,
    limit: usize,
) -> Result<usize, ProviderError> {
    let mut total = 0_usize;
    let mut buf = [0_u8; 4096];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|_| ProviderError::Classified(Failure::ProtocolFrameLimit))?;
        if n == 0 {
            return Ok(total);
        }
        total = total
            .checked_add(n)
            .ok_or(ProviderError::Classified(Failure::ProtocolFrameLimit))?;
        if total > limit {
            return Err(ProviderError::Classified(Failure::ProtocolFrameLimit));
        }
    }
}

fn verify_ancestor_chain(
    path: &Path,
    allow_temp_ancestors_for_test: bool,
) -> Result<(), ProviderError> {
    let Some(parent) = path.parent() else {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    };
    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component.as_os_str());
        if current == Path::new("/") {
            continue;
        }
        let meta = fs::symlink_metadata(&current)
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = meta.mode();
            let is_sticky_system_tmp = allow_temp_ancestors_for_test
                && (current == Path::new("/tmp") || current == Path::new("/var/tmp"))
                && (mode & 0o1000) != 0;
            if !is_sticky_system_tmp {
                if (mode & 0o022) != 0 {
                    return Err(ProviderError::LaunchRefused(
                        AiProviderLaunchRefusal::IdentityMismatch,
                    ));
                }
                verify_safe_unix_owner(meta.uid())?;
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn verify_safe_unix_owner(file_uid: u32) -> Result<(), ProviderError> {
    if file_uid == 0 {
        return Ok(());
    }
    let current = current_unix_uid().ok_or(ProviderError::LaunchRefused(
        AiProviderLaunchRefusal::ProbeFailed,
    ))?;
    if file_uid != current {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn current_unix_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    #[cfg(target_os = "linux")]
    {
        if let Ok(meta) = fs::metadata("/proc/self") {
            return Some(meta.uid());
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Ok(meta) = fs::metadata(exe)
    {
        return Some(meta.uid());
    }
    None
}

/// Process-wide nonblocking exclusive lease registry keyed by dedicated OS user.
static USER_LEASES: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

fn user_leases() -> &'static Mutex<BTreeSet<String>> {
    USER_LEASES.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// Nonblocking exclusive lease bound to one dedicated OS user across runtimes
/// and host processes via a mandatory OS-level file lock (`flock`) opened with
/// `O_NOFOLLOW` under a trusted non-world-writable parent directory.
pub(crate) struct AntigravityUserLeaseGuard {
    isolated_os_user: String,
    _file_lock: File,
}

impl AntigravityUserLeaseGuard {
    /// Atomically acquires a nonblocking exclusive lease for `isolated_os_user`
    /// using both the process-local user set and the mandatory cross-process OS
    /// lock file at `os_lock_path`.
    ///
    /// Fails immediately with [`ProviderError::RateLimited`] if another
    /// runtime, host, or process holds the lease, or with
    /// [`ProviderError::InvalidConfiguration`] if the parent directory is
    /// group/world-writable or a symlink, or if `os_lock_path` is a symlink or
    /// non-regular file.
    pub(crate) fn try_acquire(
        isolated_os_user: &str,
        os_lock_path: &Path,
    ) -> Result<Self, ProviderError> {
        let mut active = user_leases().lock().map_err(|_| ProviderError::Rejected)?;
        if active.contains(isolated_os_user) {
            return Err(ProviderError::RateLimited);
        }

        let file_lock = acquire_os_user_file_lock(os_lock_path)?;

        active.insert(isolated_os_user.to_owned());
        Ok(Self {
            isolated_os_user: isolated_os_user.to_owned(),
            _file_lock: file_lock,
        })
    }
}

/// Verifies `os_lock_path`'s parent directory (non-symlink, safe owner, not
/// group/world-writable) and ancestors (non-symlink, not non-sticky
/// world-writable), opens `os_lock_path` atomically with `O_NOFOLLOW`, checks
/// `fstat` regular-file/owner/mode invariants, and acquires a nonblocking
/// exclusive OS file lock.
pub(crate) fn acquire_os_user_file_lock(os_lock_path: &Path) -> Result<File, ProviderError> {
    validate_clean_absolute_path(os_lock_path, "os_lock_path")?;
    verify_lock_parent_chain(os_lock_path)?;

    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(os_lock_path).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return ProviderError::InvalidConfiguration(
                "antigravity-acp os_lock_path cannot be a symlink".to_owned(),
            );
        }
        let _ = err;
        ProviderError::Unavailable
    })?;

    let fd_meta = file.metadata().map_err(|_| ProviderError::Unavailable)?;
    if !fd_meta.is_file() {
        return Err(ProviderError::InvalidConfiguration(
            "antigravity-acp os_lock_path must be a regular file".to_owned(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        verify_safe_unix_owner(fd_meta.uid()).map_err(|_| {
            ProviderError::InvalidConfiguration(
                "antigravity-acp os_lock_path must be owned by root or the host user".to_owned(),
            )
        })?;
        if (fd_meta.mode() & 0o022) != 0 {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp os_lock_path cannot be group or world writable".to_owned(),
            ));
        }
    }

    file.try_lock().map_err(|_| ProviderError::RateLimited)?;
    Ok(file)
}

fn verify_lock_parent_chain(lock_path: &Path) -> Result<(), ProviderError> {
    let Some(parent) = lock_path.parent() else {
        return Err(ProviderError::InvalidConfiguration(
            "antigravity-acp os_lock_path must have a parent directory".to_owned(),
        ));
    };
    let mut current = PathBuf::new();
    for component in parent.components() {
        current.push(component.as_os_str());
        if current == Path::new("/") {
            continue;
        }
        let meta = fs::symlink_metadata(&current).map_err(|_| ProviderError::Unavailable)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(ProviderError::InvalidConfiguration(
                "antigravity-acp os_lock_dir ancestry cannot contain symlinks".to_owned(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = meta.mode();
            let is_direct_parent = current == parent;
            if is_direct_parent {
                if (mode & 0o022) != 0 {
                    return Err(ProviderError::InvalidConfiguration(
                        "antigravity-acp os_lock_dir cannot be group or world writable".to_owned(),
                    ));
                }
                verify_safe_unix_owner(meta.uid()).map_err(|_| {
                    ProviderError::InvalidConfiguration(
                        "antigravity-acp os_lock_dir must be owned by root or the host user"
                            .to_owned(),
                    )
                })?;
            } else {
                let is_sticky_root_dir = (mode & 0o1000) != 0 && meta.uid() == 0;
                if !is_sticky_root_dir {
                    if (mode & 0o022) != 0 {
                        return Err(ProviderError::InvalidConfiguration(
                            "antigravity-acp os_lock_dir ancestor cannot be group or world writable"
                                .to_owned(),
                        ));
                    }
                    verify_safe_unix_owner(meta.uid()).map_err(|_| {
                        ProviderError::InvalidConfiguration(
                            "antigravity-acp os_lock_dir ancestor has unsafe owner".to_owned(),
                        )
                    })?;
                }
            }
        }
    }
    Ok(())
}

impl Drop for AntigravityUserLeaseGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = user_leases().lock() {
            active.remove(&self.isolated_os_user);
        }
    }
}

/// Process termination handle owned by a launched Antigravity ACP instance.
pub(crate) trait AntigravityKillHandle: Send + Sync {
    fn terminate(&self);
    fn is_killed(&self) -> bool;
}

/// Launched ACP wire transport paired with its process-group kill handle.
pub(in crate::providers) struct LaunchedAntigravityProcess {
    pub(in crate::providers) transport: Arc<dyn AcpWireTransport>,
    pub(in crate::providers) kill: Arc<dyn AntigravityKillHandle>,
}

/// Private concrete launcher boundary (never publicly injectable).
#[async_trait]
pub(in crate::providers) trait AntigravityLauncher: Send + Sync {
    /// Checks whether the registration matches a reviewed official release
    /// manifest before any capacity reservation or spawn.
    fn check_release_admission(
        &self,
        registration: &AiAntigravityAcpRegistration,
    ) -> Result<AiAntigravityAcpReleaseManifestEntry, ProviderError>;

    /// Verifies and launches one isolated `antigravity-acp` process.
    ///
    /// # Drop-cleanup contract
    ///
    /// Callers race this future against cancellation, UI disconnect, and
    /// `startup_timeout`. If the returned future is dropped before resolving
    /// to `Ok(LaunchedAntigravityProcess)`, implementations **must**
    /// synchronously terminate and reap any partially spawned child process
    /// group in the future's `Drop` implementation so no orphaned process can
    /// outlive the caller's OS-user lease.
    async fn launch(
        &self,
        registration: &AiAntigravityAcpRegistration,
        manifest: &AiAntigravityAcpReleaseManifestEntry,
    ) -> Result<LaunchedAntigravityProcess, ProviderError>;
}

/// Private production launcher whose official release allowlist is **empty**
/// in Slice A (`REVIEWED_OFFICIAL_RELEASES = &[]`).
pub(crate) struct AntigravityProductionLauncher;

#[async_trait]
impl AntigravityLauncher for AntigravityProductionLauncher {
    fn check_release_admission(
        &self,
        registration: &AiAntigravityAcpRegistration,
    ) -> Result<AiAntigravityAcpReleaseManifestEntry, ProviderError> {
        if AiAntigravityAcpPlatform::current() != Some(registration.platform()) {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::VersionUnsupported,
            ));
        }
        registration
            .match_reviewed_release(REVIEWED_OFFICIAL_RELEASES)
            .copied()
            .ok_or(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::VersionUnsupported,
            ))
    }

    async fn launch(
        &self,
        registration: &AiAntigravityAcpRegistration,
        manifest: &AiAntigravityAcpReleaseManifestEntry,
    ) -> Result<LaunchedAntigravityProcess, ProviderError> {
        // Re-check release admission immediately before verification/spawn.
        let checked = self.check_release_admission(registration)?;
        if checked != *manifest {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        let verified =
            verify_executable_before_probe(registration.executable_path(), manifest, false)?;
        probe_verified_version_output(&verified, manifest, registration.empty_cwd())?;
        reverify_executable_unchanged(&verified, manifest, false)?;
        // Unreachable in Slice A while `REVIEWED_OFFICIAL_RELEASES` is empty.
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported,
        ))
    }
}
