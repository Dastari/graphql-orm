//! Shell, launcher, and scripting-interpreter denylist for updater executables.

/// Shell interpreter basenames and stems refused as updater executables.
const FORBIDDEN_SHELL_STEMS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "ksh",
    "csh",
    "tcsh",
    "ash",
    "mksh",
    "rbash",
    "cmd",
    "powershell",
    "pwsh",
];

/// Launcher, privilege-escalation, and scripting-interpreter stems refused as
/// updater executables (including suffixed variants such as `python3.12` or
/// `bash.real`).
const FORBIDDEN_LAUNCHER_OR_INTERPRETER_STEMS: &[&str] = &[
    "env",
    "busybox",
    "toybox",
    "sudo",
    "doas",
    "su",
    "runuser",
    "pkexec",
    "xargs",
    "find",
    "nohup",
    "timeout",
    "setsid",
    "chroot",
    "stdbuf",
    "nice",
    "ionice",
    "script",
    "exec",
    "ssh",
    "python",
    "perl",
    "ruby",
    "node",
    "nodejs",
    "deno",
    "bun",
    "php",
    "lua",
    "luajit",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "tclsh",
    "expect",
    "osascript",
    "wscript",
    "cscript",
    "mshta",
    "rundll32",
];

/// Returns whether a lowercase executable basename names a shell, generic
/// launcher, privilege-escalation wrapper, or scripting interpreter (including
/// suffixed variants such as `bash.real`, `sh.distrib`, `python3.12`, or
/// `node-20`).
pub(super) fn is_forbidden_updater_executable_name(lower_name: &str) -> bool {
    if matches!(
        lower_name.rsplit('.').next(),
        Some("bat" | "cmd" | "ps1" | "vbs" | "js" | "mjs" | "cjs" | "py" | "pl" | "rb" | "sh")
    ) {
        return true;
    }
    let primary = lower_name.split(['.', '-']).next().unwrap_or(lower_name);
    let alpha_prefix = primary.trim_end_matches(|ch: char| ch.is_ascii_digit());
    let candidates = [lower_name, primary, alpha_prefix];
    candidates.iter().any(|candidate| {
        FORBIDDEN_SHELL_STEMS.contains(candidate)
            || FORBIDDEN_LAUNCHER_OR_INTERPRETER_STEMS.contains(candidate)
    })
}
