//! Opt-in retained-session storage registration and exact session launches.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::registration::AiClaudeCodeRegistration;
use crate::ProviderError;

/// Longest path Claude Code maps to a project directory name without
/// truncating it and appending a hash.
const MAXIMUM_EXACT_PROJECT_PATH: usize = 200;
/// `/` plus the canonical hyphenated UUID naming one session directory.
const SESSION_COMPONENT_BYTES: usize = 37;
const MAXIMUM_WORKING_ROOT: usize = MAXIMUM_EXACT_PROJECT_PATH - SESSION_COMPONENT_BYTES;
const MAXIMUM_CONFIG_ROOT: usize = 1_024;

/// Directory in the config root holding `<session id>/{home,cache,tmp}`. This
/// adapter's own name; Claude Code does not use it.
pub(super) const LAUNCH_DIRECTORY: &str = "graphql-orm-ai-launch";
pub(super) const LAUNCH_SUBDIRECTORIES: [&str; 3] = ["home", "cache", "tmp"];

fn invalid(message: &str) -> ProviderError {
    ProviderError::InvalidConfiguration(message.to_owned())
}

fn validate_root(root: &str, maximum: usize) -> Result<(), ProviderError> {
    let valid = root.len() <= maximum
        && root.strip_prefix('/').is_some_and(|rest| {
            rest.split('/').all(|segment| {
                !matches!(segment, "" | "." | "..")
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            })
        });
    if valid {
        Ok(())
    } else {
        Err(invalid("invalid Claude Code retained-session root"))
    }
}

/// Whether a forwarded host variable could move files a session writes out of
/// the registered storage.
fn relocates_storage(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.starts_with("XDG_")
        || matches!(
            name.as_str(),
            "HOME" | "CLAUDE_CONFIG_DIR" | "CLAUDE_CODE_TMPDIR" | "TMPDIR" | "TMP" | "TEMP"
        )
}

fn contains_path(outer: &str, inner: &str) -> bool {
    inner == outer
        || inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Storage in which one registration may keep Claude Code sessions between
/// runs.
///
/// Attaching this to a registration with
/// [`AiClaudeCodeRegistration::with_retained_sessions`] is the opt-in.
/// Without it every turn is run-scoped and passes `--no-session-persistence`.
///
/// Both roots are private directories owned by the host's own user:
///
/// - the *config root* is the `CLAUDE_CONFIG_DIR` the factory sets. Claude Code
///   writes session transcripts below it, **including prompt text and any
///   resolved entity-reference data a prompt carried**. The adapter adds
///   `graphql-orm-ai-launch/<session id>/`, the home, cache and temporary
///   directory of that session's processes;
/// - the *working root* holds one empty directory per session, named by the
///   session ID and used as that session's working directory.
///
/// The Claude Code process must see both roots at exactly these paths, because
/// the transcript location is derived from the working directory's path.
/// Neither path may go through a symbolic link.
#[derive(Clone, PartialEq, Eq)]
pub struct AiClaudeCodeRetainedSessions {
    config_root: String,
    working_root: String,
    namespace: String,
}

impl std::fmt::Debug for AiClaudeCodeRetainedSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiClaudeCodeRetainedSessions")
            .finish_non_exhaustive()
    }
}

impl AiClaudeCodeRetainedSessions {
    /// Declares the two storage roots and the signed-in account they belong to.
    ///
    /// `account_namespace` is a host-computed SHA-256 digest that must change
    /// whenever the login identity or the underlying storage changes, and must
    /// not change with the model or effort. The crate never reads the login
    /// itself.
    ///
    /// Changing any of the three values changes [`Self::namespace`], and
    /// sessions kept under the old value can then be neither resumed nor
    /// deleted through the new one. Drain and delete them first.
    ///
    /// # Errors
    ///
    /// Rejects a digest that is not canonical lowercase SHA-256, roots that
    /// are not clean absolute paths made of ASCII letters, digits, `.`, `_`
    /// and `-`, a working root longer than 163 bytes, and roots that are equal
    /// or nested in one another.
    pub fn new(
        config_root: impl Into<String>,
        working_root: impl Into<String>,
        account_namespace: impl AsRef<str>,
    ) -> Result<Self, ProviderError> {
        let config_root = config_root.into();
        let working_root = working_root.into();
        let account_namespace = account_namespace.as_ref();
        validate_root(&config_root, MAXIMUM_CONFIG_ROOT)?;
        validate_root(&working_root, MAXIMUM_WORKING_ROOT)?;
        if contains_path(&config_root, &working_root) || contains_path(&working_root, &config_root)
        {
            return Err(invalid("Claude Code retained-session roots overlap"));
        }
        if !crate::valid_sha256(account_namespace) {
            return Err(invalid("invalid Claude Code account namespace"));
        }
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/claude-code-retained-namespace/v1\0");
        for value in [account_namespace, &config_root, &working_root] {
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        }
        Ok(Self {
            namespace: hex::encode(hasher.finalize()),
            config_root,
            working_root,
        })
    }

    /// `CLAUDE_CONFIG_DIR` the factory must set for every retained launch.
    pub fn config_root(&self) -> &str {
        &self.config_root
    }

    /// Directory holding one working directory per retained session.
    pub fn working_root(&self) -> &str {
        &self.working_root
    }

    /// Digest binding cursors to this exact account and storage.
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Marks both roots as this namespace's storage. Performs blocking I/O.
    ///
    /// Run this **once, when the storage is created**, not on every start.
    /// Creating, resuming and deleting sessions all require the marks, so that
    /// an unmounted or swapped root is an error and is never mistaken for a
    /// root whose sessions are already gone. Marking on every start would
    /// defeat that.
    ///
    /// Both directories must already exist, be owned by the current user and
    /// be closed to group and other writes. Repeating the call on storage that
    /// is already marked succeeds and changes nothing.
    ///
    /// # Errors
    ///
    /// Rejects unsafe roots, marks of another namespace, storage where only
    /// one root is marked (as after a crash during this call, see the local
    /// harness guide), an unmarked working root that is not empty, and
    /// every non-Unix platform.
    pub fn provision(&self) -> Result<(), ProviderError> {
        super::retained_store::provision(self)
    }

    pub(super) fn session_directory(&self, session_id: Uuid) -> String {
        format!("{}/{session_id}", self.working_root)
    }

    /// Directory name Claude Code derives from a session's working directory:
    /// every byte that is not an ASCII letter or digit becomes `-`. Exact only
    /// because the roots are restricted by [`Self::new`].
    pub(super) fn project_directory(&self, session_id: Uuid) -> String {
        self.session_directory(session_id)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }
}

/// Parses only the canonical lowercase hyphenated form. `claude --resume` also
/// accepts names and search terms, so nothing looser may reach it.
pub(super) fn canonical_session_id(value: &str) -> Option<Uuid> {
    let id = Uuid::try_parse(value).ok()?;
    (!id.is_nil() && id.to_string() == value).then_some(id)
}

/// Exact launch of one retained Claude Code session.
///
/// Built by the provider and handed to
/// [`super::AiClaudeCodeProcessFactory::launch_retained`].
#[derive(Clone)]
pub struct AiClaudeCodeSessionLaunch {
    registration_identity: String,
    session_id: String,
    working_directory: String,
    arguments: Vec<String>,
    environment: Vec<(&'static str, String)>,
    resumes: bool,
}

impl std::fmt::Debug for AiClaudeCodeSessionLaunch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiClaudeCodeSessionLaunch")
            .field("resumes", &self.resumes)
            .finish_non_exhaustive()
    }
}

impl AiClaudeCodeSessionLaunch {
    pub(in crate::providers) fn new(
        registration: &AiClaudeCodeRegistration,
        session_id: Uuid,
        resumes: bool,
    ) -> Result<Self, ProviderError> {
        let retained = registration
            .retained_sessions()
            .ok_or(ProviderError::Unsupported)?;
        if registration
            .launch_profile()
            .environment_allowlist()
            .iter()
            .any(|name| relocates_storage(name))
        {
            return Err(invalid(
                "Claude Code environment allowlist moves retained-session storage",
            ));
        }
        let mut arguments = registration.launch_arguments().to_vec();
        if arguments.pop().as_deref() != Some("--no-session-persistence") {
            return Err(ProviderError::Rejected);
        }
        let session_id_text = session_id.to_string();
        arguments.push(if resumes { "--resume" } else { "--session-id" }.to_owned());
        arguments.push(session_id_text.clone());
        let launch = format!("{}/{LAUNCH_DIRECTORY}/{session_id}", retained.config_root());
        let [home, cache, temporary] = LAUNCH_SUBDIRECTORIES.map(|name| format!("{launch}/{name}"));
        let environment = vec![
            ("CLAUDE_CONFIG_DIR", retained.config_root().to_owned()),
            ("HOME", home),
            ("XDG_CACHE_HOME", cache),
            ("TMPDIR", temporary.clone()),
            ("CLAUDE_CODE_TMPDIR", temporary),
        ];
        Ok(Self {
            registration_identity: registration.identity().to_owned(),
            session_id: session_id_text,
            working_directory: retained.session_directory(session_id),
            arguments,
            environment,
            resumes,
        })
    }

    /// Whether this launch was built for `registration`.
    pub(in crate::providers) fn belongs_to(&self, registration: &AiClaudeCodeRegistration) -> bool {
        self.registration_identity == registration.identity()
    }

    /// Exact argument vector, excluding `argv[0]`, to pass verbatim. It
    /// replaces [`AiClaudeCodeRegistration::launch_arguments`] for this
    /// launch.
    pub fn arguments(&self) -> &[String] {
        &self.arguments
    }

    /// Variables the process must run with, set last so that they win over
    /// anything the factory sets or forwards.
    ///
    /// They point the config, home, cache and temporary directory at existing
    /// directories in the registered storage. Claude Code writes logs naming
    /// the session below its cache directory, and deletion can only remove
    /// what is in that storage.
    pub fn environment(&self) -> &[(&'static str, String)] {
        &self.environment
    }

    /// Existing directory the process must be started in.
    pub fn working_directory(&self) -> &str {
        &self.working_directory
    }

    /// Canonical UUID of the session.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Whether the launch continues an existing session rather than creating
    /// one.
    pub const fn resumes(&self) -> bool {
        self.resumes
    }
}
