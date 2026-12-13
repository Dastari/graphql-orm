//! Backup metadata identity and pre-import compatibility gate for
//! [`crate::AiSchemaModule`].
//!
//! Recording the AI schema module identity (module ID, semantic version, and
//! compiled fingerprint) in backup metadata allows an older `graphql-orm-ai`
//! build to refuse a backup created by a newer schema module **before** any
//! database import, transaction, or partial write occurs.
//!
//! Backups created by an older schema module or carrying a different compiled
//! fingerprint for the same schema module version keep the existing reviewed
//! mismatch path (`OrmAiRuntimeRecoveryService::reconcile_restore` and
//! `OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore`). Backups taken
//! before this identity existed carry no entry under
//! [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`] and continue through the existing
//! path unless [`AiBackupRestorePreflight::require_identity`] is enabled.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::future::Future;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::runtime::ai_schema_module_fingerprint;
use crate::{AI_SCHEMA_MODULE_ID, AI_SCHEMA_MODULE_VERSION, AiError};

/// Opaque, namespaced backup manifest metadata key owned by `graphql-orm-ai`.
pub const AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY: &str =
    "com.dastari.graphql-orm-ai/schema-module-identity";

/// Current JSON payload format version for [`AiBackupSchemaModuleIdentity`].
pub const AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION: u32 = 1;

/// Maximum UTF-8 byte length accepted for a serialized
/// [`AiBackupSchemaModuleIdentity`] metadata value.
pub const MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES: usize = 512;

const MAX_SCHEMA_MODULE_VERSION_BYTES: usize = 64;
const MIN_SCHEMA_MODULE_FINGERPRINT_HEX_LEN: usize = 16;
const MAX_SCHEMA_MODULE_FINGERPRINT_HEX_LEN: usize = 64;

/// Schema-module identity recorded in backup metadata.
///
/// Metadata loaded from a backup file is untrusted input. Parsing enforces
/// [`MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES`], rejects unknown or duplicate
/// fields and control characters, and validates the format version, module ID,
/// canonical `MAJOR.MINOR.PATCH` version, and lowercase hex fingerprint.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AiBackupSchemaModuleIdentity {
    /// Payload format version; must equal
    /// [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION`].
    pub format_version: u32,
    /// Stable schema module identifier; must equal [`AI_SCHEMA_MODULE_ID`].
    pub module_id: String,
    /// Canonical semantic schema module version (`MAJOR.MINOR.PATCH`).
    pub version: String,
    /// Compiled lowercase hexadecimal schema module fingerprint.
    pub fingerprint: String,
}

impl AiBackupSchemaModuleIdentity {
    /// Builds the backup metadata identity for the running `graphql-orm-ai`
    /// build's compiled [`crate::AiSchemaModule`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if the compiled module
    /// fingerprint cannot be computed or fails validation.
    pub fn current() -> Result<Self, AiError> {
        let identity = Self {
            format_version: AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION,
            module_id: AI_SCHEMA_MODULE_ID.to_owned(),
            version: AI_SCHEMA_MODULE_VERSION.to_owned(),
            fingerprint: ai_schema_module_fingerprint()?,
        };
        identity
            .validate()
            .map_err(|error| AiError::InvalidConfiguration(error.to_string()))?;
        Ok(identity)
    }

    /// Constructs and validates an explicit schema-module backup identity.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError::MalformedModuleIdentity`] when
    /// `module_id`, `version`, or `fingerprint` violates the identity contract.
    pub fn new(
        module_id: impl Into<String>,
        version: impl Into<String>,
        fingerprint: impl Into<String>,
    ) -> Result<Self, AiBackupRestorePreflightError> {
        let identity = Self {
            format_version: AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION,
            module_id: module_id.into(),
            version: version.into(),
            fingerprint: fingerprint.into(),
        };
        identity.validate()?;
        Ok(identity)
    }

    /// Validates all fields of this identity against the strict format,
    /// module-ID, version, and fingerprint contracts.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError::MalformedModuleIdentity`] on
    /// the first violation.
    pub fn validate(&self) -> Result<(), AiBackupRestorePreflightError> {
        if self.format_version != AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION {
            return Err(AiBackupRestorePreflightError::malformed(
                "unsupported schema module identity format version",
            ));
        }
        if self.module_id != AI_SCHEMA_MODULE_ID {
            return Err(AiBackupRestorePreflightError::malformed(
                "unexpected schema module id",
            ));
        }
        let _ = parse_schema_module_version(&self.version)?;
        if !is_valid_module_fingerprint(&self.fingerprint) {
            return Err(AiBackupRestorePreflightError::malformed(
                "invalid schema module fingerprint",
            ));
        }
        Ok(())
    }

    /// Encodes this identity as a bounded compact JSON metadata value.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if validation fails, JSON
    /// serialization fails, or the encoded value exceeds
    /// [`MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES`].
    pub fn encode_metadata_value(&self) -> Result<String, AiError> {
        self.validate()
            .map_err(|error| AiError::InvalidConfiguration(error.to_string()))?;
        let encoded = serde_json::to_string(self).map_err(|_| {
            AiError::InvalidConfiguration("cannot encode AI backup identity".into())
        })?;
        if encoded.len() > MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES {
            return Err(AiError::InvalidConfiguration(
                "encoded AI backup identity exceeds byte bound".to_owned(),
            ));
        }
        Ok(encoded)
    }

    /// Returns the `(key, value)` pair to store in neutral backup metadata.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if encoding fails.
    pub fn metadata_entry(&self) -> Result<(String, String), AiError> {
        Ok((
            AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY.to_owned(),
            self.encode_metadata_value()?,
        ))
    }

    /// Returns the `(key, value)` backup metadata entry for the running build.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if the current module identity
    /// cannot be computed or encoded.
    pub fn current_metadata_entry() -> Result<(String, String), AiError> {
        Self::current()?.metadata_entry()
    }

    /// Writes this identity into a backup metadata map under
    /// [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if encoding fails.
    pub fn write_to_metadata(
        &self,
        metadata: &mut BTreeMap<String, String>,
    ) -> Result<(), AiError> {
        let (key, value) = self.metadata_entry()?;
        metadata.insert(key, value);
        Ok(())
    }

    /// Writes the running build's schema module identity into a backup metadata
    /// map under [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if the current module identity
    /// cannot be computed or encoded.
    pub fn write_current_to_metadata(
        metadata: &mut BTreeMap<String, String>,
    ) -> Result<(), AiError> {
        Self::current()?.write_to_metadata(metadata)
    }

    /// Parses and validates an untrusted serialized metadata value with strict
    /// size and schema bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError::MalformedModuleIdentity`] if
    /// `raw` exceeds [`MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES`], contains
    /// control characters, fails strict JSON decoding, or violates field
    /// validation rules.
    pub fn parse_metadata_value(raw: &str) -> Result<Self, AiBackupRestorePreflightError> {
        if raw.is_empty() {
            return Err(AiBackupRestorePreflightError::malformed(
                "schema module identity value is empty",
            ));
        }
        if raw.len() > MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES {
            return Err(AiBackupRestorePreflightError::malformed(
                "schema module identity value exceeds byte bound",
            ));
        }
        if raw
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
        {
            return Err(AiBackupRestorePreflightError::malformed(
                "schema module identity contains disallowed control characters",
            ));
        }
        let parsed: Self = serde_json::from_str(raw).map_err(|_| {
            AiBackupRestorePreflightError::malformed("invalid schema module identity JSON")
        })?;
        parsed.validate()?;
        Ok(parsed)
    }

    /// Reads and validates the AI schema module identity from a backup metadata
    /// map, returning `Ok(None)` when no identity entry is present.
    ///
    /// Absence indicates a backup created before identity recording existed.
    /// Presence of a malformed value always fails closed.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError::MalformedModuleIdentity`] when
    /// the key is present and its value fails bounded parsing or validation.
    pub fn read_from_metadata(
        metadata: &BTreeMap<String, String>,
    ) -> Result<Option<Self>, AiBackupRestorePreflightError> {
        match metadata.get(AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY) {
            Some(raw) => Self::parse_metadata_value(raw).map(Some),
            None => Ok(None),
        }
    }
}

/// Typed pre-import refusal produced when backup metadata fails AI schema
/// module compatibility checks.
///
/// Every variant refuses restore before any database import, transaction, or
/// partial write runs.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum AiBackupRestorePreflightError {
    /// Backup metadata declares a newer AI schema module version than the
    /// running build.
    #[error(
        "backup schema module {module_id} version {backup_version} is newer than running version {running_version}; restore refused before import"
    )]
    NewerSchemaModule {
        /// Stable schema module identifier.
        module_id: String,
        /// Schema module version recorded in the backup.
        backup_version: String,
        /// Schema module version compiled into the running build.
        running_version: String,
        /// Schema module fingerprint recorded in the backup.
        backup_fingerprint: String,
        /// Schema module fingerprint compiled into the running build.
        running_fingerprint: String,
    },
    /// Backup metadata lacks the required AI schema module identity entry while
    /// strict identity mode ([`AiBackupRestorePreflight::require_identity`]) is
    /// enabled.
    #[error(
        "backup metadata is missing required AI schema module identity for {module_id} under key {expected_key}; restore refused before import"
    )]
    MissingModuleIdentity {
        /// Stable schema module identifier expected by the running build.
        module_id: String,
        /// Manifest metadata key that was required to be present.
        expected_key: String,
    },
    /// Backup metadata carries a malformed, oversized, or unsupported AI schema
    /// module identity entry.
    #[error("malformed AI schema module backup identity: {reason}")]
    MalformedModuleIdentity {
        /// Content-free validation failure reason.
        reason: String,
    },
}

impl AiBackupRestorePreflightError {
    fn malformed(reason: &'static str) -> Self {
        Self::MalformedModuleIdentity {
            reason: reason.to_owned(),
        }
    }
}

/// Pre-import compatibility outcome for AI schema module backup metadata.
///
/// This value admits proceeding to row import only. It does **not** prove
/// backup authenticity, database integrity, or post-restore readiness, and it
/// never opens [`crate::AiRuntimeStartGate`]. After importing rows, hosts must
/// still run [`crate::OrmAiRuntimeRecoveryService::reconcile_restore`] and
/// [`crate::OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiBackupRestorePreflightDecision {
    /// Backup metadata matches the running schema module version and
    /// fingerprint.
    ExactMatch {
        /// Validated module identity parsed from backup metadata.
        backup_identity: AiBackupSchemaModuleIdentity,
    },
    /// Backup metadata declares the same schema module version as the running
    /// build, but a different compiled fingerprint.
    ///
    /// Row import may proceed on a compatible physical schema, and post-restore
    /// reconciliation routes through the existing reviewed-mismatch path
    /// (`AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH` and explicit
    /// [`crate::OrmAiRuntimeRecoveryService::acknowledge_reviewed_restore`]).
    SameVersionFingerprintMismatch {
        /// Validated module identity parsed from backup metadata.
        backup_identity: AiBackupSchemaModuleIdentity,
        /// Compiled schema module fingerprint of the running build.
        running_fingerprint: String,
    },
    /// Backup metadata declares an older schema module version than the
    /// running build. Row import may proceed on a compatible physical schema,
    /// and post-restore reconciliation keeps the reviewed-mismatch path.
    OlderModule {
        /// Validated module identity parsed from backup metadata.
        backup_identity: AiBackupSchemaModuleIdentity,
    },
    /// Backup metadata has no AI schema module identity entry (for example a
    /// backup taken before identity recording existed) and strict identity mode
    /// is disabled. Restore falls back to the existing post-restore
    /// reconciliation path.
    LegacyWithoutIdentity,
}

impl AiBackupRestorePreflightDecision {
    /// Returns the parsed backup module identity, when one was recorded.
    pub fn backup_identity(&self) -> Option<&AiBackupSchemaModuleIdentity> {
        match self {
            Self::ExactMatch { backup_identity }
            | Self::SameVersionFingerprintMismatch {
                backup_identity, ..
            }
            | Self::OlderModule { backup_identity } => Some(backup_identity),
            Self::LegacyWithoutIdentity => None,
        }
    }

    /// Returns the recorded backup schema module fingerprint, when present.
    pub fn snapshot_module_fingerprint(&self) -> Option<&str> {
        self.backup_identity()
            .map(|identity| identity.fingerprint.as_str())
    }
}

/// Failure returned by [`AiBackupRestorePreflight::guard_import`].
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AiGuardedRestoreError<E> {
    /// Backup metadata failed pre-import compatibility checks; the import
    /// callback was never invoked.
    #[error(transparent)]
    Preflight(#[from] AiBackupRestorePreflightError),
    /// The caller's import callback returned an error after preflight admitted
    /// the backup.
    #[error(transparent)]
    Import(E),
}

/// Failure returned by [`AiBackupRestorePreflight::restore_backup_rows`].
#[cfg(any(feature = "sqlite", feature = "postgres"))]
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AiBackupRestoreError {
    /// Backup metadata failed pre-import compatibility checks; no database
    /// transaction or write ran.
    #[error(transparent)]
    Preflight(#[from] AiBackupRestorePreflightError),
    /// The underlying ORM backup runtime failed while importing rows.
    #[error("AI backup row import failed: {0}")]
    Import(#[from] graphql_orm::Error),
}

/// Pre-import compatibility gate for AI schema module backup metadata.
///
/// Comparing the backup metadata against the running build before importing
/// rows ensures an older `graphql-orm-ai` build refuses a backup from a newer
/// schema module (or with a malformed identity) with zero rows written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiBackupRestorePreflight {
    running: AiBackupSchemaModuleIdentity,
    running_version: (u64, u64, u64),
    require_identity: bool,
}

impl AiBackupRestorePreflight {
    /// Builds a preflight gate for the running build's compiled
    /// [`crate::AiSchemaModule`].
    ///
    /// By default, backups lacking [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`] are
    /// admitted as [`AiBackupRestorePreflightDecision::LegacyWithoutIdentity`].
    /// Call [`Self::require_identity`] to refuse missing identities once all
    /// retained backups record one.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] if the current module identity
    /// cannot be computed or validated.
    pub fn for_current_module() -> Result<Self, AiError> {
        let running = AiBackupSchemaModuleIdentity::current()?;
        Self::for_module(running).map_err(|error| AiError::InvalidConfiguration(error.to_string()))
    }

    /// Builds a preflight gate for an explicit running module identity.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError::MalformedModuleIdentity`] if
    /// `running` violates the identity contract.
    pub fn for_module(
        running: AiBackupSchemaModuleIdentity,
    ) -> Result<Self, AiBackupRestorePreflightError> {
        running.validate()?;
        let running_version = parse_schema_module_version(&running.version)?;
        Ok(Self {
            running,
            running_version,
            require_identity: false,
        })
    }

    /// Controls whether backups lacking [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`]
    /// are refused before import.
    ///
    /// Defaults to `false` so pre-identity backups continue through the
    /// existing reviewed-restore path. Enable `require_identity(true)` only
    /// after deploying identity recording on all writers and aging out older
    /// pre-identity backups.
    #[must_use]
    pub fn require_identity(mut self, required: bool) -> Self {
        self.require_identity = required;
        self
    }

    /// Returns whether backups lacking [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`]
    /// are refused before import.
    pub fn requires_identity(&self) -> bool {
        self.require_identity
    }

    /// Returns the running build's schema module identity used for comparison.
    pub fn running_identity(&self) -> &AiBackupSchemaModuleIdentity {
        &self.running
    }

    /// Evaluates an untrusted backup metadata map before any rows are imported.
    ///
    /// Callers must pass the **authenticated** manifest metadata from the same
    /// snapshot whose rows are about to be restored (not an unsealed sidecar or
    /// metadata from a different snapshot). Wiring this check inside
    /// `graphql-orm-backup`'s `RestoreMetadataValidator` receives authenticated
    /// manifest-chain metadata automatically.
    ///
    /// - Absent [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`] returns
    ///   [`AiBackupRestorePreflightDecision::LegacyWithoutIdentity`] when
    ///   `requires_identity()` is `false`, or fails closed with
    ///   [`AiBackupRestorePreflightError::MissingModuleIdentity`] when
    ///   `requires_identity()` is `true`.
    /// - Malformed values fail closed with
    ///   [`AiBackupRestorePreflightError::MalformedModuleIdentity`].
    /// - Newer module versions fail closed with
    ///   [`AiBackupRestorePreflightError::NewerSchemaModule`].
    /// - Equal module versions with a matching fingerprint return
    ///   [`AiBackupRestorePreflightDecision::ExactMatch`].
    /// - Equal module versions with a mismatched fingerprint return
    ///   [`AiBackupRestorePreflightDecision::SameVersionFingerprintMismatch`]
    ///   so restore proceeds through the existing reviewed-mismatch path
    ///   (`reconcile_restore` / `acknowledge_reviewed_restore`).
    /// - Older module versions return
    ///   [`AiBackupRestorePreflightDecision::OlderModule`].
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError`] when restore must be refused
    /// before any import begins.
    pub fn check_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<AiBackupRestorePreflightDecision, AiBackupRestorePreflightError> {
        let backup = AiBackupSchemaModuleIdentity::read_from_metadata(metadata)?;
        self.check_identity(backup.as_ref())
    }

    /// Evaluates one optional raw metadata value stored under
    /// [`AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY`].
    ///
    /// Callers must supply the value read from the authenticated manifest of
    /// the same snapshot whose rows are being restored.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError`] when `raw` is malformed,
    /// missing under strict identity mode, or names a newer schema module.
    pub fn check_metadata_value(
        &self,
        raw: Option<&str>,
    ) -> Result<AiBackupRestorePreflightDecision, AiBackupRestorePreflightError> {
        let backup = raw
            .map(AiBackupSchemaModuleIdentity::parse_metadata_value)
            .transpose()?;
        self.check_identity(backup.as_ref())
    }

    /// Compares an already parsed optional backup identity against the running
    /// build.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestorePreflightError`] when `backup` fails
    /// validation, is absent while [`Self::requires_identity`] is `true`, or
    /// declares a newer schema module version.
    pub fn check_identity(
        &self,
        backup: Option<&AiBackupSchemaModuleIdentity>,
    ) -> Result<AiBackupRestorePreflightDecision, AiBackupRestorePreflightError> {
        let Some(backup) = backup else {
            if self.require_identity {
                return Err(AiBackupRestorePreflightError::MissingModuleIdentity {
                    module_id: self.running.module_id.clone(),
                    expected_key: AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY.to_owned(),
                });
            }
            return Ok(AiBackupRestorePreflightDecision::LegacyWithoutIdentity);
        };
        backup.validate()?;
        let backup_version = parse_schema_module_version(&backup.version)?;
        match backup_version.cmp(&self.running_version) {
            Ordering::Greater => Err(AiBackupRestorePreflightError::NewerSchemaModule {
                module_id: backup.module_id.clone(),
                backup_version: backup.version.clone(),
                running_version: self.running.version.clone(),
                backup_fingerprint: backup.fingerprint.clone(),
                running_fingerprint: self.running.fingerprint.clone(),
            }),
            Ordering::Less => Ok(AiBackupRestorePreflightDecision::OlderModule {
                backup_identity: backup.clone(),
            }),
            Ordering::Equal => {
                if backup.fingerprint == self.running.fingerprint {
                    Ok(AiBackupRestorePreflightDecision::ExactMatch {
                        backup_identity: backup.clone(),
                    })
                } else {
                    Ok(
                        AiBackupRestorePreflightDecision::SameVersionFingerprintMismatch {
                            backup_identity: backup.clone(),
                            running_fingerprint: self.running.fingerprint.clone(),
                        },
                    )
                }
            }
        }
    }

    /// Evaluates backup metadata before invoking a caller-supplied async import
    /// operation.
    ///
    /// Callers must pass the **authenticated** manifest metadata from the same
    /// snapshot that `import` will restore. When preflight refuses the backup,
    /// `import` is never called and no database transaction or partial write
    /// occurs.
    ///
    /// # Errors
    ///
    /// Returns [`AiGuardedRestoreError::Preflight`] before invoking `import`,
    /// or [`AiGuardedRestoreError::Import`] if `import` fails after preflight
    /// admits the backup.
    pub async fn guard_import<T, E, F, Fut>(
        &self,
        metadata: &BTreeMap<String, String>,
        import: F,
    ) -> Result<(AiBackupRestorePreflightDecision, T), AiGuardedRestoreError<E>>
    where
        F: FnOnce(&AiBackupRestorePreflightDecision) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let decision = self.check_metadata(metadata)?;
        let imported = import(&decision)
            .await
            .map_err(AiGuardedRestoreError::Import)?;
        Ok((decision, imported))
    }

    /// Validates backup metadata and, only when admitted, restores rows by
    /// streaming one table at a time through
    /// [`graphql_orm::graphql::orm::GraphqlOrmBackupRuntime::restore_backup_rows`].
    ///
    /// Callers must pass the **authenticated** manifest metadata from the same
    /// snapshot as `backup_schema` and `source`. Refuses newer-module,
    /// malformed, and (when `require_identity(true)` is set) missing backup
    /// metadata before polling `source`, opening any transaction, or touching
    /// target tables.
    ///
    /// # Errors
    ///
    /// Returns [`AiBackupRestoreError::Preflight`] before any database work
    /// starts, or [`AiBackupRestoreError::Import`] if row restoration fails.
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    pub async fn restore_backup_rows<S>(
        &self,
        database: &graphql_orm::db::Database<crate::AiOrmBackend>,
        metadata: &BTreeMap<String, String>,
        backup_schema: &graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot,
        current_schema: &graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot,
        source: &mut S,
        context: &graphql_orm::graphql::orm::RestoreContext,
    ) -> Result<AiBackupRestorePreflightDecision, AiBackupRestoreError>
    where
        S: graphql_orm::graphql::orm::BackupTableRowSource + ?Sized,
    {
        use graphql_orm::graphql::orm::GraphqlOrmBackupRuntime;

        let decision = self.check_metadata(metadata)?;
        database
            .restore_backup_rows(backup_schema, current_schema, source, context)
            .await?;
        Ok(decision)
    }
}

fn parse_schema_module_version(
    raw: &str,
) -> Result<(u64, u64, u64), AiBackupRestorePreflightError> {
    if raw.is_empty() || raw.len() > MAX_SCHEMA_MODULE_VERSION_BYTES {
        return Err(AiBackupRestorePreflightError::malformed(
            "invalid schema module version",
        ));
    }
    let mut parts = raw.split('.');
    let Some(major) = parts.next() else {
        return Err(AiBackupRestorePreflightError::malformed(
            "invalid schema module version",
        ));
    };
    let Some(minor) = parts.next() else {
        return Err(AiBackupRestorePreflightError::malformed(
            "invalid schema module version",
        ));
    };
    let Some(patch) = parts.next() else {
        return Err(AiBackupRestorePreflightError::malformed(
            "invalid schema module version",
        ));
    };
    if parts.next().is_some() {
        return Err(AiBackupRestorePreflightError::malformed(
            "invalid schema module version",
        ));
    }
    Ok((
        parse_version_component(major)?,
        parse_version_component(minor)?,
        parse_version_component(patch)?,
    ))
}

fn parse_version_component(component: &str) -> Result<u64, AiBackupRestorePreflightError> {
    let bytes = component.as_bytes();
    if bytes.is_empty()
        || !bytes.iter().all(u8::is_ascii_digit)
        || (bytes.len() > 1 && bytes[0] == b'0')
    {
        return Err(AiBackupRestorePreflightError::malformed(
            "invalid schema module version",
        ));
    }
    component
        .parse::<u64>()
        .map_err(|_| AiBackupRestorePreflightError::malformed("invalid schema module version"))
}

fn is_valid_module_fingerprint(fingerprint: &str) -> bool {
    let len = fingerprint.len();
    (MIN_SCHEMA_MODULE_FINGERPRINT_HEX_LEN..=MAX_SCHEMA_MODULE_FINGERPRINT_HEX_LEN).contains(&len)
        && fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_identity(version: &str, fingerprint: &str) -> AiBackupSchemaModuleIdentity {
        AiBackupSchemaModuleIdentity::new(AI_SCHEMA_MODULE_ID, version, fingerprint)
            .expect("valid sample identity")
    }

    #[test]
    fn current_identity_round_trips_through_metadata_entry() {
        let current = AiBackupSchemaModuleIdentity::current().expect("current identity");
        assert_eq!(
            current.format_version,
            AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION
        );
        assert_eq!(current.module_id, AI_SCHEMA_MODULE_ID);
        assert_eq!(current.version, AI_SCHEMA_MODULE_VERSION);

        let mut metadata = BTreeMap::new();
        AiBackupSchemaModuleIdentity::write_current_to_metadata(&mut metadata)
            .expect("write current metadata");
        let raw = metadata
            .get(AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY)
            .expect("metadata key present");
        assert!(raw.len() <= MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES);

        let parsed = AiBackupSchemaModuleIdentity::read_from_metadata(&metadata)
            .expect("read current metadata")
            .expect("identity present");
        assert_eq!(parsed, current);

        let preflight = AiBackupRestorePreflight::for_current_module().expect("preflight");
        assert_eq!(
            preflight
                .check_metadata(&metadata)
                .expect("same-version backup admitted"),
            AiBackupRestorePreflightDecision::ExactMatch {
                backup_identity: current,
            }
        );
    }

    #[test]
    fn preflight_is_send_sync_and_ref_unwind_safe() {
        fn assert_bounds<T: Send + Sync + std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
        assert_bounds::<AiBackupSchemaModuleIdentity>();
        assert_bounds::<AiBackupRestorePreflight>();
    }

    #[test]
    fn compiled_schema_module_fingerprint_matches_pinned_golden_for_current_version() {
        const PINNED_AI_SCHEMA_MODULE_VERSION: &str = "0.93.0";
        #[cfg(not(feature = "_mssql"))]
        const PINNED_AI_SCHEMA_MODULE_FINGERPRINT: &str = "5332a84d1a8ef5e1";
        #[cfg(feature = "_mssql")]
        const PINNED_AI_SCHEMA_MODULE_FINGERPRINT: &str = "f28555e6ec4f6375";

        let current = AiBackupSchemaModuleIdentity::current().expect("current identity");
        assert_eq!(
            current.version, PINNED_AI_SCHEMA_MODULE_VERSION,
            "AI_SCHEMA_MODULE_VERSION changed; update PINNED_AI_SCHEMA_MODULE_VERSION and \
             PINNED_AI_SCHEMA_MODULE_FINGERPRINT together"
        );
        assert_eq!(
            current.fingerprint, PINNED_AI_SCHEMA_MODULE_FINGERPRINT,
            "compiled AI schema module fingerprint drifted while AI_SCHEMA_MODULE_VERSION is still \
             {PINNED_AI_SCHEMA_MODULE_VERSION}; bump AI_SCHEMA_MODULE_VERSION when the schema \
             module fingerprint changes (do not ship a new fingerprint under an unchanged version)"
        );
    }

    #[test]
    fn newer_module_versions_are_refused_with_numeric_semver_ordering() {
        let running = sample_identity("0.88.0", "1111111111111111");
        let preflight = AiBackupRestorePreflight::for_module(running.clone()).expect("preflight");

        for newer_version in ["0.88.1", "0.89.0", "0.100.0", "1.0.0", "2.0.0"] {
            let backup = sample_identity(newer_version, "2222222222222222");
            let mut metadata = BTreeMap::new();
            backup
                .write_to_metadata(&mut metadata)
                .expect("write newer metadata");
            let err = preflight
                .check_metadata(&metadata)
                .expect_err("newer version must be refused");
            assert_eq!(
                err,
                AiBackupRestorePreflightError::NewerSchemaModule {
                    module_id: AI_SCHEMA_MODULE_ID.to_owned(),
                    backup_version: newer_version.to_owned(),
                    running_version: "0.88.0".to_owned(),
                    backup_fingerprint: "2222222222222222".to_owned(),
                    running_fingerprint: running.fingerprint.clone(),
                }
            );
        }
    }

    #[test]
    fn older_same_version_mismatch_and_legacy_modes_route_as_configured() {
        let running = sample_identity("0.88.0", "1111111111111111");
        let preflight = AiBackupRestorePreflight::for_module(running.clone()).expect("preflight");
        assert!(!preflight.requires_identity());

        let older = sample_identity("0.87.9", "aaaaaaaaaaaaaaaa");
        let mut older_meta = BTreeMap::new();
        older
            .write_to_metadata(&mut older_meta)
            .expect("write older metadata");
        assert_eq!(
            preflight
                .check_metadata(&older_meta)
                .expect("older backup admitted for reviewed path"),
            AiBackupRestorePreflightDecision::OlderModule {
                backup_identity: older,
            }
        );

        let empty_meta = BTreeMap::new();
        assert_eq!(
            preflight
                .check_metadata(&empty_meta)
                .expect("legacy backup without identity admitted by default"),
            AiBackupRestorePreflightDecision::LegacyWithoutIdentity
        );

        let strict_preflight = preflight.clone().require_identity(true);
        assert!(strict_preflight.requires_identity());
        assert_eq!(
            strict_preflight
                .check_metadata(&empty_meta)
                .expect_err("strict mode must refuse backups lacking identity"),
            AiBackupRestorePreflightError::MissingModuleIdentity {
                module_id: AI_SCHEMA_MODULE_ID.to_owned(),
                expected_key: AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY.to_owned(),
            }
        );

        let divergent = sample_identity("0.88.0", "bbbbbbbbbbbbbbbb");
        let mut divergent_meta = BTreeMap::new();
        divergent
            .write_to_metadata(&mut divergent_meta)
            .expect("write same-version mismatched fingerprint");
        let decision = preflight
            .check_metadata(&divergent_meta)
            .expect("same version with mismatched fingerprint routes to reviewed mismatch path");
        assert_eq!(
            decision,
            AiBackupRestorePreflightDecision::SameVersionFingerprintMismatch {
                backup_identity: divergent,
                running_fingerprint: running.fingerprint,
            }
        );
        assert_eq!(
            decision.snapshot_module_fingerprint(),
            Some("bbbbbbbbbbbbbbbb")
        );
    }

    #[test]
    fn malformed_untrusted_identities_fail_closed() {
        let preflight = AiBackupRestorePreflight::for_current_module().expect("preflight");
        let oversized = format!(
            r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"{}"}}"#,
            "a".repeat(MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES)
        );
        let cases = [
            "".to_owned(),
            "{".to_owned(),
            "null".to_owned(),
            "[]".to_owned(),
            oversized,
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"0123456789abcdef"}}"#
            ) + "\n",
            format!(
                r#"{{"formatVersion":2,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"0123456789abcdef"}}"#
            ),
            r#"{"formatVersion":1,"moduleId":"com.example.other","version":"0.85.0","fingerprint":"0123456789abcdef"}"#
                .to_owned(),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"0123456789abcdef","extra":true}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.86.0","version":"0.85.0","fingerprint":"0123456789abcdef"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85","fingerprint":"0123456789abcdef"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0.1","fingerprint":"0123456789abcdef"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.085.0","fingerprint":"0123456789abcdef"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0-rc.1","fingerprint":"0123456789abcdef"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"999999999999999999999999.0.0","fingerprint":"0123456789abcdef"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"deadbeef"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"0123456789ABCDEF"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"0123456789abcdeg"}}"#
            ),
            format!(
                r#"{{"formatVersion":1,"moduleId":"{AI_SCHEMA_MODULE_ID}","version":"0.85.0","fingerprint":"{}"}}"#,
                "a".repeat(65)
            ),
        ];

        for raw in cases {
            let mut metadata = BTreeMap::new();
            metadata.insert(AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY.to_owned(), raw.clone());
            assert!(
                matches!(
                    preflight.check_metadata(&metadata),
                    Err(AiBackupRestorePreflightError::MalformedModuleIdentity { .. })
                ),
                "malformed metadata must fail closed: {raw:?}"
            );
        }
    }

    #[cfg(feature = "sqlite")]
    mod sqlite_restore_regression {
        use std::sync::Arc;

        use agql_auth::FixedClock;
        use graphql_orm::graphql::orm::{
            ApplyOptions, BackupRow, GraphqlOrmBackupRuntime, GraphqlOrmSchemaSnapshot,
            OrmSchemaModule, RestoreContext, SchemaModuleDescriptor,
            backup_descriptors_from_entities, stable_schema_module_fingerprint,
        };
        use graphql_orm::prelude::{Database, SqliteBackend};
        use time::OffsetDateTime;
        use uuid::Uuid;

        use super::*;
        use crate::persistence::{AiSessionRecord, CreateAiSessionRecordInput};
        use crate::{
            AiRestoreIssueSeverity, AiRuntimeStartGate, AiSchemaModule, OrmAiRestoreFactCollector,
            OrmAiRuntimeRecoveryService,
        };

        async fn migrated_sqlite() -> Database<SqliteBackend> {
            let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
                .await
                .expect("open in-memory SQLite");
            let module = AiSchemaModule;
            let plan = db
                .schema()
                .plan_migration_to_entities(
                    "ai-backup-preflight-v1",
                    "AI module",
                    module.entities(),
                )
                .await
                .expect("plan AI migration");
            db.schema()
                .apply_migration(&plan, ApplyOptions::default())
                .await
                .expect("apply AI migration");
            db
        }

        async fn export_ai_tables(
            db: &Database<SqliteBackend>,
        ) -> (GraphqlOrmSchemaSnapshot, BTreeMap<String, Vec<BackupRow>>) {
            let entities = AiSchemaModule.entities().to_vec();
            let schema = db.schema_snapshot("ai-backup-preflight-v1", &entities);
            let mut descriptors = db.list_backup_entities(&entities);
            descriptors.sort_by_key(|d| (d.export_order, d.table_name.clone()));
            let mut snapshot = db
                .begin_consistent_snapshot()
                .await
                .expect("begin backup snapshot");
            let mut rows = BTreeMap::new();
            for descriptor in &descriptors {
                let exported = db
                    .export_table_rows(&mut snapshot, descriptor)
                    .await
                    .expect("export table rows");
                rows.insert(descriptor.table_name.clone(), exported);
            }
            drop(snapshot);
            (schema, rows)
        }

        async fn assert_all_ai_tables_empty(db: &Database<SqliteBackend>) {
            let (_schema, rows_by_table) = export_ai_tables(db).await;
            for entity in AiSchemaModule.entities() {
                let rows = rows_by_table
                    .get(entity.table_name)
                    .expect("every AI schema module table must be exported");
                assert!(
                    rows.is_empty(),
                    "refused restore must leave {} untouched, found {} rows",
                    entity.table_name,
                    rows.len()
                );
            }
        }

        fn simulated_module_identity(version: &'static str) -> AiBackupSchemaModuleIdentity {
            let module = AiSchemaModule;
            let descriptor = SchemaModuleDescriptor::new(
                AI_SCHEMA_MODULE_ID,
                version,
                crate::AI_TABLE_NAMESPACE,
            );
            let fingerprint = stable_schema_module_fingerprint(
                &descriptor,
                &backup_descriptors_from_entities(module.entities()),
                module.restore_hooks(),
            );
            AiBackupSchemaModuleIdentity::new(AI_SCHEMA_MODULE_ID, version, fingerprint)
                .expect("simulated identity should validate")
        }

        #[tokio::test]
        async fn sqlite_restore_preflight_refuses_newer_and_malformed_with_zero_rows_and_preserves_older_same_and_legacy_paths()
         {
            let now = OffsetDateTime::from_unix_timestamp(1_900_000_000).expect("timestamp");
            let clock = Arc::new(FixedClock::new(now));

            let source = migrated_sqlite().await;
            OrmAiRuntimeRecoveryService::new(source.clone(), clock.clone())
                .readiness_proof()
                .await
                .expect("source records first live epoch");
            let session_id = Uuid::new_v4();
            AiSessionRecord::insert(
                &source,
                CreateAiSessionRecordInput {
                    execution_selection: None,
                    id: session_id,
                    owner_principal_kind: "user".to_owned(),
                    owner_subject: "preflight-owner".to_owned(),
                    tenant_id: Some("tenant-1".to_owned()),
                    scope_kind: "project".to_owned(),
                    scope_id: "proj-1".to_owned(),
                    title: "backup preflight session".to_owned(),
                    title_revision: 0,
                    title_source: "default".to_owned(),
                    state: "active".to_owned(),
                    stream_head: 0,
                    message_head: 0,
                    last_activity_at: now.unix_timestamp(),
                    archived_at: None,
                    deleted_at: None,
                },
            )
            .await
            .expect("seed source AI session");

            let (backup_schema, exported_rows) = export_ai_tables(&source).await;
            let entities = AiSchemaModule.entities().to_vec();

            // 1. Newer-module backup is refused BEFORE import with zero rows written.
            let older_running = simulated_module_identity("0.84.0");
            let older_preflight =
                AiBackupRestorePreflight::for_module(older_running.clone()).expect("preflight");
            let mut newer_meta = BTreeMap::new();
            AiBackupSchemaModuleIdentity::write_current_to_metadata(&mut newer_meta)
                .expect("record current module identity");

            let newer_target = migrated_sqlite().await;
            let newer_target_schema =
                newer_target.schema_snapshot("ai-backup-preflight-v1", &entities);
            let err = older_preflight
                .restore_backup_rows(
                    &newer_target,
                    &newer_meta,
                    &backup_schema,
                    &newer_target_schema,
                    &mut exported_rows.clone(),
                    &RestoreContext::empty_database(),
                )
                .await
                .expect_err("older build must refuse newer-module backup before import");
            assert!(matches!(
                err,
                AiBackupRestoreError::Preflight(
                    AiBackupRestorePreflightError::NewerSchemaModule {
                        ref backup_version,
                        ref running_version,
                        ..
                    }
                ) if backup_version == AI_SCHEMA_MODULE_VERSION && running_version == "0.84.0"
            ));
            assert_all_ai_tables_empty(&newer_target).await;

            // 2. Malformed identity is refused before import with zero rows written.
            let current_preflight =
                AiBackupRestorePreflight::for_current_module().expect("current preflight");
            let bad_meta = BTreeMap::from([(
                AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY.to_owned(),
                "{not-json".to_owned(),
            )]);
            let bad_target = migrated_sqlite().await;
            let bad_schema = bad_target.schema_snapshot("ai-backup-preflight-v1", &entities);
            let err = current_preflight
                .restore_backup_rows(
                    &bad_target,
                    &bad_meta,
                    &backup_schema,
                    &bad_schema,
                    &mut exported_rows.clone(),
                    &RestoreContext::empty_database(),
                )
                .await
                .expect_err("malformed identity must be refused");
            assert!(matches!(
                err,
                AiBackupRestoreError::Preflight(
                    AiBackupRestorePreflightError::MalformedModuleIdentity { .. }
                )
            ));
            assert_all_ai_tables_empty(&bad_target).await;

            // 2b. Same-version fingerprint mismatch routes to the existing reviewed-mismatch path.
            let mut same_ver_mismatch_meta = BTreeMap::new();
            sample_identity(AI_SCHEMA_MODULE_VERSION, "0000000000000000")
                .write_to_metadata(&mut same_ver_mismatch_meta)
                .expect("write same-version mismatched identity");
            let same_ver_target = migrated_sqlite().await;
            let same_ver_schema =
                same_ver_target.schema_snapshot("ai-backup-preflight-v1", &entities);
            let same_ver_decision = current_preflight
                .restore_backup_rows(
                    &same_ver_target,
                    &same_ver_mismatch_meta,
                    &backup_schema,
                    &same_ver_schema,
                    &mut exported_rows.clone(),
                    &RestoreContext::empty_database(),
                )
                .await
                .expect("same-version fingerprint mismatch routes to reviewed path");
            assert!(matches!(
                same_ver_decision,
                AiBackupRestorePreflightDecision::SameVersionFingerprintMismatch { .. }
            ));
            let same_ver_recovery =
                OrmAiRuntimeRecoveryService::new(same_ver_target.clone(), clock.clone());
            let same_ver_applied = same_ver_recovery
                .reconcile_restore(
                    &OrmAiRestoreFactCollector::new(same_ver_target.clone()),
                    same_ver_decision
                        .snapshot_module_fingerprint()
                        .expect("backup fingerprint"),
                    Some("operator".to_owned()),
                )
                .await
                .expect("reconcile same-version mismatch restore");
            assert!(same_ver_applied.plan().plan().issues.iter().any(|issue| {
                issue.severity == AiRestoreIssueSeverity::Fatal
                    && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
            }));
            let same_ver_proof = same_ver_recovery
                .acknowledge_reviewed_restore(
                    same_ver_applied.epoch_id(),
                    "operator",
                    "reviewed same-version fingerprint mismatch",
                )
                .await
                .expect("acknowledge same-version mismatch restore");
            AiRuntimeStartGate::new(
                crate::runtime::ai_schema_module_fingerprint().expect("fingerprint"),
            )
            .open(&same_ver_proof)
            .expect("open start gate after reviewed same-version mismatch");

            // 2c. Strict require_identity(true) refuses backups lacking identity with zero rows.
            let strict_preflight = current_preflight.clone().require_identity(true);
            let strict_target = migrated_sqlite().await;
            let strict_schema = strict_target.schema_snapshot("ai-backup-preflight-v1", &entities);
            let err = strict_preflight
                .restore_backup_rows(
                    &strict_target,
                    &BTreeMap::new(),
                    &backup_schema,
                    &strict_schema,
                    &mut exported_rows.clone(),
                    &RestoreContext::empty_database(),
                )
                .await
                .expect_err("strict preflight must refuse legacy backup without identity");
            assert!(matches!(
                err,
                AiBackupRestoreError::Preflight(
                    AiBackupRestorePreflightError::MissingModuleIdentity { .. }
                )
            ));
            assert_all_ai_tables_empty(&strict_target).await;

            // 3. Older-module backup takes the existing reviewed-mismatch path.
            let older_backup_id = simulated_module_identity("0.84.0");
            let mut older_backup_meta = BTreeMap::new();
            older_backup_id
                .write_to_metadata(&mut older_backup_meta)
                .expect("write older backup metadata");
            let older_target = migrated_sqlite().await;
            let older_target_schema =
                older_target.schema_snapshot("ai-backup-preflight-v1", &entities);
            let decision = current_preflight
                .restore_backup_rows(
                    &older_target,
                    &older_backup_meta,
                    &backup_schema,
                    &older_target_schema,
                    &mut exported_rows.clone(),
                    &RestoreContext::empty_database(),
                )
                .await
                .expect("older-module backup restores for reviewed reconciliation");
            assert_eq!(
                decision,
                AiBackupRestorePreflightDecision::OlderModule {
                    backup_identity: older_backup_id.clone(),
                }
            );
            assert!(
                AiSessionRecord::find_by_id(&older_target, &session_id)
                    .await
                    .expect("read restored session")
                    .is_some()
            );
            let recovery = OrmAiRuntimeRecoveryService::new(older_target.clone(), clock.clone());
            let applied = recovery
                .reconcile_restore(
                    &OrmAiRestoreFactCollector::new(older_target.clone()),
                    decision
                        .snapshot_module_fingerprint()
                        .expect("older backup fingerprint"),
                    Some("operator".to_owned()),
                )
                .await
                .expect("reconcile older-module restore");
            assert!(applied.plan().plan().issues.iter().any(|issue| {
                issue.severity == AiRestoreIssueSeverity::Fatal
                    && issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"
            }));
            let proof = recovery
                .acknowledge_reviewed_restore(
                    applied.epoch_id(),
                    "operator",
                    "reviewed older-module restore",
                )
                .await
                .expect("acknowledge older-module restore");
            let gate = AiRuntimeStartGate::new(
                crate::runtime::ai_schema_module_fingerprint().expect("fingerprint"),
            );
            gate.open(&proof)
                .expect("open start gate after reviewed older restore");

            // 4. Same-version backup restores normally without fingerprint mismatch.
            let mut same_meta = BTreeMap::new();
            AiBackupSchemaModuleIdentity::write_current_to_metadata(&mut same_meta)
                .expect("write current metadata");
            let same_target = migrated_sqlite().await;
            let same_target_schema =
                same_target.schema_snapshot("ai-backup-preflight-v1", &entities);
            let decision = current_preflight
                .restore_backup_rows(
                    &same_target,
                    &same_meta,
                    &backup_schema,
                    &same_target_schema,
                    &mut exported_rows.clone(),
                    &RestoreContext::empty_database(),
                )
                .await
                .expect("same-version backup restores normally");
            assert!(matches!(
                decision,
                AiBackupRestorePreflightDecision::ExactMatch { .. }
            ));
            let same_recovery =
                OrmAiRuntimeRecoveryService::new(same_target.clone(), clock.clone());
            let same_applied = same_recovery
                .reconcile_restore(
                    &OrmAiRestoreFactCollector::new(same_target.clone()),
                    decision
                        .snapshot_module_fingerprint()
                        .expect("same-version fingerprint"),
                    Some("operator".to_owned()),
                )
                .await
                .expect("reconcile same-version restore");
            assert!(
                !same_applied
                    .plan()
                    .plan()
                    .issues
                    .iter()
                    .any(|issue| issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH")
            );
            same_recovery
                .acknowledge_reviewed_restore(
                    same_applied.epoch_id(),
                    "operator",
                    "reviewed same-version restore",
                )
                .await
                .expect("acknowledge same-version restore");

            // 5. Legacy backup with no identity takes the existing path.
            let legacy_target = migrated_sqlite().await;
            let legacy_target_schema =
                legacy_target.schema_snapshot("ai-backup-preflight-v1", &entities);
            let decision = current_preflight
                .restore_backup_rows(
                    &legacy_target,
                    &BTreeMap::new(),
                    &backup_schema,
                    &legacy_target_schema,
                    &mut exported_rows.clone(),
                    &RestoreContext::empty_database(),
                )
                .await
                .expect("legacy backup without identity takes existing path");
            assert_eq!(
                decision,
                AiBackupRestorePreflightDecision::LegacyWithoutIdentity
            );
            assert!(
                AiSessionRecord::find_by_id(&legacy_target, &session_id)
                    .await
                    .expect("read legacy restored session")
                    .is_some()
            );
            let legacy_recovery =
                OrmAiRuntimeRecoveryService::new(legacy_target.clone(), clock.clone());
            let legacy_applied = legacy_recovery
                .reconcile_restore(
                    &OrmAiRestoreFactCollector::new(legacy_target.clone()),
                    crate::runtime::ai_schema_module_fingerprint().expect("fingerprint"),
                    Some("operator".to_owned()),
                )
                .await
                .expect("reconcile legacy restore");
            legacy_recovery
                .acknowledge_reviewed_restore(
                    legacy_applied.epoch_id(),
                    "operator",
                    "reviewed legacy restore",
                )
                .await
                .expect("acknowledge legacy restore");
        }
    }
}
