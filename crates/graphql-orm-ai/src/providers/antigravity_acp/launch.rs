//! Official executable verification, minimal sanitized child environment,
//! nonblocking exclusive OS-user leasing, process-group reaping, and private
//! production launcher for Antigravity ACP.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::{Command, Stdio};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use super::registration::{
    AiAntigravityAcpRegistration, AiAntigravityAcpReleaseManifestEntry,
    OFFICIAL_EXECUTABLE_BASENAME, REVIEWED_OFFICIAL_RELEASES, is_mutable_or_temp_path,
    validate_clean_absolute_path,
};
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use crate::AiProviderFailureCategory as Failure;
use crate::providers::acp::AcpWireTransport;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::providers::acp::classified;
use crate::{AiProviderLaunchRefusal, ProviderError};

/// Maximum official binary size hashed before probing (512 MiB).
const MAX_EXECUTABLE_HASH_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum stderr bytes drained and discarded per process before failing closed.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(super) const MAX_STDERR_DRAIN_BYTES: usize = 64 * 1024;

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

/// Verified on-disk executable inode identity and pinned `O_NOFOLLOW | O_CLOEXEC`
/// file descriptor captured before probing so execution uses the exact verified
/// inode rather than re-opening by path.
#[derive(Clone)]
pub(crate) struct VerifiedExecutableImage {
    pub(crate) path: PathBuf,
    pub(crate) sha256: String,
    #[cfg(unix)]
    pub(crate) dev: u64,
    #[cfg(unix)]
    pub(crate) ino: u64,
    #[cfg(unix)]
    pub(crate) len: u64,
    #[cfg(unix)]
    pub(crate) ctime: i64,
    #[cfg(unix)]
    pub(crate) ctime_nsec: i64,
    #[cfg(unix)]
    pub(crate) mtime: i64,
    #[cfg(unix)]
    pub(crate) mtime_nsec: i64,
    #[cfg(unix)]
    pub(crate) file: Arc<File>,
}

impl std::fmt::Debug for VerifiedExecutableImage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("VerifiedExecutableImage");
        debug
            .field("path", &self.path)
            .field("sha256", &self.sha256);
        #[cfg(unix)]
        debug
            .field("dev", &self.dev)
            .field("ino", &self.ino)
            .field("len", &self.len);
        debug.finish_non_exhaustive()
    }
}

impl PartialEq for VerifiedExecutableImage {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.path == other.path
                && self.sha256 == other.sha256
                && self.dev == other.dev
                && self.ino == other.ino
                && self.len == other.len
                && self.ctime == other.ctime
                && self.ctime_nsec == other.ctime_nsec
                && self.mtime == other.mtime
                && self.mtime_nsec == other.mtime_nsec
        }
        #[cfg(not(unix))]
        {
            self.path == other.path && self.sha256 == other.sha256
        }
    }
}

impl Eq for VerifiedExecutableImage {}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn metadata_matches_verified_inode(
    meta: &fs::Metadata,
    verified: &VerifiedExecutableImage,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.is_file()
        && meta.nlink() > 0
        && meta.dev() == verified.dev
        && meta.ino() == verified.ino
        && meta.len() == verified.len
        && meta.ctime() == verified.ctime
        && meta.ctime_nsec() == verified.ctime_nsec
        && meta.mtime() == verified.mtime
        && meta.mtime_nsec() == verified.mtime_nsec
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

    let mut open_options = OpenOptions::new();
    open_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = open_options.open(path).map_err(|err| {
        #[cfg(unix)]
        if err.raw_os_error() == Some(libc::ELOOP) {
            return ProviderError::LaunchRefused(AiProviderLaunchRefusal::IdentityMismatch);
        }
        let _ = err;
        ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed)
    })?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let mut file = {
        use std::os::fd::AsRawFd;
        if file.as_raw_fd() < 3 {
            let dup = rustix::io::fcntl_dupfd_cloexec(&file, 3)
                .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
            File::from(dup)
        } else {
            file
        }
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let mut file = file;
    let fd_meta = file
        .metadata()
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    if !fd_meta.is_file() || fd_meta.len() == 0 || fd_meta.len() > MAX_EXECUTABLE_HASH_BYTES {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }

    #[cfg(unix)]
    let (dev, ino, mode, uid, ctime, ctime_nsec, mtime, mtime_nsec) = {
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
        (
            fd_meta.dev(),
            fd_meta.ino(),
            mode,
            fd_meta.uid(),
            fd_meta.ctime(),
            fd_meta.ctime_nsec(),
            fd_meta.mtime(),
            fd_meta.mtime_nsec(),
        )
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
    let post_meta = file
        .metadata()
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    if !post_meta.is_file() || post_meta.len() != total {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if post_meta.dev() != dev
            || post_meta.ino() != ino
            || post_meta.mode() != mode
            || post_meta.uid() != uid
            || post_meta.ctime() != ctime
            || post_meta.ctime_nsec() != ctime_nsec
            || post_meta.mtime() != mtime
            || post_meta.mtime_nsec() != mtime_nsec
        {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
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
        #[cfg(unix)]
        len: total,
        #[cfg(unix)]
        ctime,
        #[cfg(unix)]
        ctime_nsec,
        #[cfg(unix)]
        mtime,
        #[cfg(unix)]
        mtime_nsec,
        #[cfg(unix)]
        file: Arc::new(file),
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

// Only the reviewed host operating systems support the probe lifecycle.
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod version;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod stdio;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) mod child;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy)]
pub(super) enum VerifiedStdioMode {
    VersionProbe,
    AcpPiped,
}

#[cfg(any(target_os = "macos", all(target_os = "linux", test)))]
pub(super) fn ensure_readonly_mount_flags(
    flags: rustix::fs::StatVfsMountFlags,
) -> Result<(), ProviderError> {
    if flags.contains(rustix::fs::StatVfsMountFlags::RDONLY) {
        Ok(())
    } else {
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ))
    }
}

/// Builds a sanitized `Command` that executes the exact verified binary image.
///
/// On Linux this executes directly through `/proc/self/fd/<fd>` after proving
/// `/proc` and `/proc/self/fd` are kernel `procfs` (`PROC_SUPER_MAGIC`) and
/// that the descriptor still resolves to the verified `(dev, ino)` with safe
/// mode and owner. The caller **must** keep `verified` alive across
/// `Command::spawn()`.
///
/// On macOS, which has no descriptor-based `execve`, production launches
/// require the verified image and its parent directory to reside on a
/// read-only (`ST_RDONLY`) mount and re-verify non-symlink inode identity.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn build_verified_command(
    verified: &VerifiedExecutableImage,
    args: &[&str],
    empty_cwd: &Path,
    stdio_mode: VerifiedStdioMode,
    allow_writable_mount_for_test: bool,
) -> Result<Command, ProviderError> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;

    let cwd_meta = fs::symlink_metadata(empty_cwd)
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    if cwd_meta.file_type().is_symlink() || !cwd_meta.file_type().is_dir() {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }

    let fd_meta = verified
        .file
        .metadata()
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
    if !metadata_matches_verified_inode(&fd_meta, verified)
        || (fd_meta.mode() & 0o111) == 0
        || (fd_meta.mode() & 0o022) != 0
        || (fd_meta.mode() & 0o6000) != 0
    {
        return Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::IdentityMismatch,
        ));
    }
    verify_safe_unix_owner(fd_meta.uid())?;

    #[cfg(target_os = "linux")]
    let mut command = {
        use std::os::fd::AsRawFd;
        let _ = allow_writable_mount_for_test;

        let proc_meta = fs::symlink_metadata("/proc")
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        if proc_meta.file_type().is_symlink() || !proc_meta.file_type().is_dir() {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        let proc_fs = rustix::fs::statfs("/proc")
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        let proc_fd_fs = rustix::fs::statfs("/proc/self/fd")
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        if proc_fs.f_type != rustix::fs::PROC_SUPER_MAGIC
            || proc_fd_fs.f_type != rustix::fs::PROC_SUPER_MAGIC
        {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }

        let raw_fd = verified.file.as_raw_fd();
        if raw_fd < 3 {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::ProbeFailed,
            ));
        }
        let fd_path = PathBuf::from(format!("/proc/self/fd/{raw_fd}"));
        let resolved_meta = fs::metadata(&fd_path)
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        if !metadata_matches_verified_inode(&resolved_meta, verified) {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }

        let mut command = Command::new(&fd_path);
        command.arg0(&verified.path);
        command
    };

    #[cfg(target_os = "macos")]
    let mut command = {
        if !allow_writable_mount_for_test {
            let fd_vfs = rustix::fs::fstatvfs(&*verified.file)
                .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
            ensure_readonly_mount_flags(fd_vfs.f_flag)?;
            let parent = verified.path.parent().ok_or(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ))?;
            let parent_vfs = rustix::fs::statvfs(parent)
                .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
            ensure_readonly_mount_flags(parent_vfs.f_flag)?;
        }
        let link_meta = fs::symlink_metadata(&verified.path)
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        if link_meta.file_type().is_symlink()
            || !metadata_matches_verified_inode(&link_meta, verified)
        {
            return Err(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::IdentityMismatch,
            ));
        }
        Command::new(&verified.path)
    };

    command
        .args(args)
        .env_clear()
        .envs(build_minimal_child_environment(&BTreeMap::new())?)
        .current_dir(empty_cwd)
        .process_group(0);
    match stdio_mode {
        VerifiedStdioMode::VersionProbe => {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
        }
        VerifiedStdioMode::AcpPiped => {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
        }
    }
    Ok(command)
}

/// Probe only the verified executable descriptor with fixed arguments and environment.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) async fn probe_verified_version_output(
    verified: &VerifiedExecutableImage,
    manifest: &AiAntigravityAcpReleaseManifestEntry,
    empty_cwd: &Path,
    allow_writable_mount_for_test: bool,
) -> Result<(), ProviderError> {
    let verified = verified.clone();
    let empty_cwd = empty_cwd.to_path_buf();
    version::run(
        move || {
            let mut command = build_verified_command(
                &verified,
                &["--version"],
                &empty_cwd,
                VerifiedStdioMode::VersionProbe,
                allow_writable_mount_for_test,
            )?;
            let child = command
                .spawn()
                .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
            drop(verified);
            Ok(child)
        },
        manifest.exact_version_output,
    )
    .await
}

#[cfg(any(target_os = "linux", target_os = "macos", all(unix, test)))]
pub(super) fn kill_process_group(pid: rustix::process::Pid) {
    use rustix::process::{Pid, Signal};
    if pid != Pid::INIT {
        let _ = rustix::process::kill_process_group(pid, Signal::KILL);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct SpawnState {
    cancelled: AtomicBool,
    // Held across spawn(), ChildGuard arming, into_stdio() transfer, and
    // teardown so dropping the launch future synchronously blocks until any
    // in-flight child is reaped and prevents any queued worker from starting.
    slot: Mutex<Option<LaunchedAntigravityProcess>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct CancelSpawn(Arc<SpawnState>);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for CancelSpawn {
    fn drop(&mut self) {
        self.0.cancelled.store(true, Ordering::Release);
        let launched = self.0.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(process) = launched {
            process.kill.terminate();
            drop(process);
        }
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[derive(Default)]
pub(super) struct SpawnTestHooks {
    pub(super) after_guard_armed: Option<Box<dyn FnOnce(rustix::process::Pid) + Send>>,
    pub(super) after_slot_stored: Option<Box<dyn FnOnce(rustix::process::Pid) + Send>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) async fn spawn_verified_child(
    verified: &VerifiedExecutableImage,
    manifest: &AiAntigravityAcpReleaseManifestEntry,
    empty_cwd: &Path,
    frame_timeout: Duration,
    allow_writable_mount_for_test: bool,
) -> Result<LaunchedAntigravityProcess, ProviderError> {
    spawn_verified_child_inner(
        verified,
        manifest,
        empty_cwd,
        frame_timeout,
        allow_writable_mount_for_test,
        #[cfg(test)]
        SpawnTestHooks::default(),
    )
    .await
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) async fn spawn_verified_child_inner(
    verified: &VerifiedExecutableImage,
    manifest: &AiAntigravityAcpReleaseManifestEntry,
    empty_cwd: &Path,
    frame_timeout: Duration,
    allow_writable_mount_for_test: bool,
    #[cfg(test)] hooks: SpawnTestHooks,
) -> Result<LaunchedAntigravityProcess, ProviderError> {
    if frame_timeout.is_zero() || frame_timeout > Duration::from_secs(3600) {
        return Err(ProviderError::InvalidRequest);
    }
    let verified = verified.clone();
    let manifest = *manifest;
    let empty_cwd = empty_cwd.to_path_buf();
    let state = Arc::new(SpawnState {
        cancelled: AtomicBool::new(false),
        slot: Mutex::new(None),
    });
    let guard = CancelSpawn(Arc::clone(&state));
    let worker_state = Arc::clone(&state);

    let spawn_result = tokio::task::spawn_blocking(move || -> Result<(), ProviderError> {
        let mut slot = worker_state
            .slot
            .lock()
            .map_err(|_| classified(Failure::TransportUnavailable))?;
        if worker_state.cancelled.load(Ordering::Acquire) {
            return Err(ProviderError::Cancelled);
        }
        let mut command = build_verified_command(
            &verified,
            manifest.fixed_argv,
            &empty_cwd,
            VerifiedStdioMode::AcpPiped,
            allow_writable_mount_for_test,
        )?;
        let child = command
            .spawn()
            .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))?;
        #[cfg(test)]
        let pid = rustix::process::Pid::from_child(&child);
        let child_guard = child::ChildGuard::new(child);
        drop(verified);
        #[cfg(test)]
        if let Some(hook) = hooks.after_guard_armed {
            hook(pid);
        }
        if worker_state.cancelled.load(Ordering::Acquire) {
            drop(child_guard);
            return Err(ProviderError::Cancelled);
        }
        let process = child_guard.into_stdio(frame_timeout)?;
        if worker_state.cancelled.load(Ordering::Acquire) {
            process.kill.terminate();
            drop(process);
            return Err(ProviderError::Cancelled);
        }
        *slot = Some(process);
        drop(slot);
        #[cfg(test)]
        if let Some(hook) = hooks.after_slot_stored {
            hook(pid);
        }
        Ok(())
    })
    .await
    .map_err(|_| classified(Failure::TransportUnavailable))?;

    spawn_result?;

    let mut slot = state
        .slot
        .lock()
        .map_err(|_| classified(Failure::TransportUnavailable))?;
    let process = slot
        .take()
        .ok_or_else(|| classified(Failure::TransportUnavailable))?;
    drop(slot);
    drop(guard);
    Ok(process)
}

/// Verifies an official binary image, probes `--version` via the verified
/// descriptor, re-verifies no on-disk swap occurred, and spawns the isolated
/// ACP process into [`child::ChildGuard`] + private stdio transport under the
/// caller's OS-user lease.
///
/// Hash workers never spawn processes, and both `--version` and ACP spawn are
/// fenced so dropping this future at any suspension point synchronously
/// prevents queued launches and reaps any started child before returning.
pub(super) async fn launch_verified_binary(
    path: &Path,
    manifest: AiAntigravityAcpReleaseManifestEntry,
    empty_cwd: &Path,
    frame_timeout: Duration,
    allow_temp_ancestors_for_test: bool,
) -> Result<LaunchedAntigravityProcess, ProviderError> {
    if frame_timeout.is_zero() || frame_timeout > Duration::from_secs(3600) {
        return Err(ProviderError::InvalidRequest);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let path = path.to_owned();
        let verified = tokio::task::spawn_blocking(move || {
            verify_executable_before_probe(&path, &manifest, allow_temp_ancestors_for_test)
        })
        .await
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))??;
        probe_verified_version_output(
            &verified,
            &manifest,
            empty_cwd,
            allow_temp_ancestors_for_test,
        )
        .await?;
        let verified_for_reverify = verified.clone();
        tokio::task::spawn_blocking(move || {
            reverify_executable_unchanged(
                &verified_for_reverify,
                &manifest,
                allow_temp_ancestors_for_test,
            )
        })
        .await
        .map_err(|_| ProviderError::LaunchRefused(AiProviderLaunchRefusal::ProbeFailed))??;
        spawn_verified_child(
            &verified,
            &manifest,
            empty_cwd,
            frame_timeout,
            allow_temp_ancestors_for_test,
        )
        .await
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (path, manifest, empty_cwd, allow_temp_ancestors_for_test);
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported,
        ))
    }
}

/// Discard currently available stderr. Only the first excess byte is read.
/// Preserve the budget across nonblocking polls. True means EOF.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(super) fn drain_stderr_bounded(
    mut reader: impl Read,
    remaining: &mut usize,
) -> Result<bool, Failure> {
    let mut buf = [0_u8; 4096];
    loop {
        let capacity = buf.len().min(remaining.saturating_add(1));
        match reader.read(&mut buf[..capacity]) {
            Ok(0) => return Ok(true),
            Ok(n) => {
                *remaining = remaining
                    .checked_sub(n)
                    .ok_or(Failure::ProtocolFrameLimit)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(_) => return Err(Failure::TransportUnavailable),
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
pub(crate) fn verify_safe_unix_owner(file_uid: u32) -> Result<(), ProviderError> {
    if file_uid == 0 || file_uid == current_unix_uid() {
        return Ok(());
    }
    Err(ProviderError::LaunchRefused(
        AiProviderLaunchRefusal::IdentityMismatch,
    ))
}

/// Returns the effective host user ID (`geteuid`) across all supported Unix
/// platforms (Linux and macOS) without falling back to executable file
/// ownership.
#[cfg(unix)]
pub(crate) fn current_unix_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Process-wide nonblocking exclusive lease registry keyed by dedicated OS user.
static USER_LEASES: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();

fn user_leases() -> &'static Mutex<BTreeSet<String>> {
    USER_LEASES.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// Nonblocking exclusive lease bound to one dedicated OS user across runtimes
/// and host processes via a mandatory OS-level file lock (`flock`) opened with
/// `O_NOFOLLOW` under a trusted non-world-writable parent directory.
///
/// Cross-process exclusion requires all host processes for an isolated OS user
/// to share the same canonical `os_lock_dir` and inode namespace.
pub(crate) struct AntigravityUserLeaseGuard {
    isolated_os_user: String,
    file_lock: OsUserFileLock,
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
            file_lock,
        })
    }

    /// The copy of the lock file that a child forked right now would hold.
    #[cfg(test)]
    pub(crate) fn inherited_lock_file_for_test(&self) -> File {
        self.file_lock.0.try_clone().unwrap()
    }
}

/// Exclusive OS file lock that is released when this value is dropped.
///
/// Closing the file would release the lock only once every descriptor for the
/// same open file is closed. A child that another thread forks holds a copy
/// until it reaches `exec`, whatever `O_CLOEXEC` says, so the lock would stay
/// held for a moment and refuse the next owner. Unlocking acts on the open
/// file itself.
#[derive(Debug)]
pub(crate) struct OsUserFileLock(File);

impl OsUserFileLock {
    /// Releases the lock. If this fails, closing the file still releases it.
    fn release(&self) {
        let _ = self.0.unlock();
    }
}

impl Drop for OsUserFileLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// Verifies `os_lock_path`'s parent directory (non-symlink, safe owner, not
/// group/world-writable) and ancestors (non-symlink, not non-sticky
/// world-writable), opens `os_lock_path` atomically with `O_NOFOLLOW`, checks
/// `fstat` regular-file/owner/mode invariants, and acquires a nonblocking
/// exclusive OS file lock.
pub(crate) fn acquire_os_user_file_lock(
    os_lock_path: &Path,
) -> Result<OsUserFileLock, ProviderError> {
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
    Ok(OsUserFileLock(file))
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
        // Release both halves under the registry lock. Another thread that
        // finds the user free must not then find the file still locked.
        let active = user_leases().lock();
        self.file_lock.release();
        if let Ok(mut active) = active {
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
/// (`REVIEWED_OFFICIAL_RELEASES = &[]`) until audited release evidence lands.
pub(crate) struct AntigravityProductionLauncher {
    frame_timeout: Duration,
}

impl AntigravityProductionLauncher {
    pub(crate) const fn new(frame_timeout: Duration) -> Self {
        Self { frame_timeout }
    }
}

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
        launch_verified_binary(
            registration.executable_path(),
            checked,
            registration.empty_cwd(),
            self.frame_timeout,
            false,
        )
        .await
    }
}
