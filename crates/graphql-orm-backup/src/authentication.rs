//! Host-keyed manifest authentication.
//!
//! The backup repository is storage, not a trust anchor: anyone who can write
//! it can rewrite payloads and recompute plain SHA-256 digests. Manifests are
//! therefore sealed with HMAC-SHA256 under a key that only the host holds, and
//! every manifest read verifies that seal before its contents are used.

use std::collections::{BTreeMap, BTreeSet};

use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::BackupError;

/// Minimum accepted length of host-supplied key material, in bytes.
pub const MIN_MANIFEST_KEY_BYTES: usize = 32;

/// HKDF salt that separates this crate's derived keys from other uses of the
/// same host key material.
const KDF_SALT: &[u8] = b"graphql-orm-backup manifest authentication";
const MAC_KEY_INFO: &[u8] = b"manifest hmac-sha256 key v1";
const KEY_ID_INFO: &[u8] = b"manifest key id v1";
/// Prefix of every MAC input, so a seal cannot be confused with another
/// HMAC computed under the same derived key.
const MAC_DOMAIN: &[u8] = b"graphql-orm-backup/manifest/hmac-sha256/v2\n";

type HmacSha256 = Hmac<Sha256>;

/// Host-held secret used to authenticate snapshot manifests.
///
/// Supply at least [`MIN_MANIFEST_KEY_BYTES`] bytes of uniformly random key
/// material from a secret store. The crate never writes the key to the backup
/// repository. It derives a dedicated MAC key with HKDF-SHA256 and a fixed
/// label, so the same material can safely serve other purposes. Derived bytes
/// are zeroed on drop, and `Debug` shows only the public key id.
#[derive(Clone)]
pub struct ManifestKey {
    mac_key: Zeroizing<[u8; 32]>,
    key_id: String,
}

impl ManifestKey {
    /// Derives a manifest key from host key material.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::InvalidManifestKey`] when the material is shorter
    /// than [`MIN_MANIFEST_KEY_BYTES`].
    pub fn from_bytes(material: &[u8]) -> Result<Self, BackupError> {
        if material.len() < MIN_MANIFEST_KEY_BYTES {
            return Err(BackupError::InvalidManifestKey {
                reason: format!(
                    "key material must be at least {MIN_MANIFEST_KEY_BYTES} bytes, got {}",
                    material.len()
                ),
            });
        }
        let kdf = Hkdf::<Sha256>::new(Some(KDF_SALT), material);
        let mut mac_key = Zeroizing::new([0_u8; 32]);
        let mut key_id = [0_u8; 8];
        kdf.expand(MAC_KEY_INFO, mac_key.as_mut())
            .and_then(|()| kdf.expand(KEY_ID_INFO, &mut key_id))
            .map_err(|_| BackupError::InvalidManifestKey {
                reason: "key derivation failed".to_string(),
            })?;
        Ok(Self {
            mac_key,
            key_id: hex(&key_id),
        })
    }

    /// Public identifier recorded in sealed manifests.
    ///
    /// It identifies which key sealed a manifest and reveals nothing about the
    /// key itself.
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    fn mac(&self, canonical: &[u8]) -> HmacSha256 {
        // HMAC accepts keys of any length, so construction cannot fail.
        let mut mac = <HmacSha256 as Mac>::new_from_slice(self.mac_key.as_ref())
            .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
        mac.update(MAC_DOMAIN);
        mac.update(canonical);
        mac
    }
}

impl std::fmt::Debug for ManifestKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManifestKey")
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

/// How manifests written before repository identity binding are treated.
///
/// Format 1 has no seal; it needs a host-held checksum pin or explicit trust
/// in unauthenticated repository contents.
/// Format 2 has a host-keyed seal but no repository identity. Repository reads
/// require explicit legacy trust for either format, and still authenticate a
/// format 2 seal. Content-key and restore-target checks always apply.
#[non_exhaustive]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum LegacyManifestPolicy {
    /// Refuse every older unbound manifest. This is the default.
    #[default]
    Refuse,
    /// Accept only format-2 manifests whose original host-keyed seal verifies.
    /// Refuses unsealed format 1 and never adopts a repository identity.
    ///
    /// This authenticates content with the key, but does not bind it to this
    /// repository. Use it only if the key was never shared across repositories;
    /// otherwise use [`Self::TrustPinned`] with independently recorded checksums.
    /// Do not prune legacy snapshots unless their ids are known from host records.
    /// Compaction refuses format-2 inputs under this policy: every such input
    /// must instead be individually pinned through [`Self::TrustPinned`].
    AcceptSealedLegacy,
    /// Accept only the listed format-1 or format-2 snapshots, each with the manifest
    /// `checksum` the host recorded while it still trusted the repository.
    /// A manifest whose contents differ from the pinned checksum is refused.
    /// The independent checksum authenticates format 1 even though it has no
    /// seal; format 2 must also pass its original host-keyed seal verification.
    TrustPinned(BTreeMap<Uuid, String>),
    /// Accept unauthenticated format-1 content as well as sealed format 2.
    ///
    /// # Warning
    /// A repository writer can forge a format-1 manifest and recompute its plain
    /// checksum. This policy accepts that unauthenticated content. Use it only
    /// after an explicit host decision to trust historical unsealed data. For
    /// Prefer [`Self::TrustPinned`] with independent checksum records. Sealed
    /// backups whose key was never shared across repositories can also use
    /// [`Self::AcceptSealedLegacy`], subject to its provenance restrictions.
    TrustUnauthenticated,
}

/// Host configuration for sealing and verifying manifests.
///
/// Attach it to the repository handle with
/// `with_manifest_authenticator`, or return it from
/// [`crate::BackupRepository::manifest_authenticator`] in a custom
/// repository. Repository handles without one refuse to read or write
/// manifests.
#[derive(Clone, Debug)]
pub struct ManifestAuthenticator {
    signing_key: ManifestKey,
    previous_keys: Vec<ManifestKey>,
    legacy: LegacyManifestPolicy,
    repository_identity: Option<Uuid>,
    known_snapshots: Option<BTreeSet<Uuid>>,
    revoked_snapshots: BTreeSet<Uuid>,
    advisory_object_size_keys: BTreeSet<String>,
}

impl ManifestAuthenticator {
    /// Configures the signing key and accepts seals made with it.
    /// Format 3 additionally requires [`Self::with_repository_identity`].
    #[must_use]
    pub fn new(key: ManifestKey) -> Self {
        Self {
            signing_key: key,
            previous_keys: Vec::new(),
            legacy: LegacyManifestPolicy::Refuse,
            repository_identity: None,
            known_snapshots: None,
            revoked_snapshots: BTreeSet::new(),
            advisory_object_size_keys: BTreeSet::new(),
        }
    }

    /// Accepts only the listed snapshots: the host's record of the snapshots
    /// that are live in this repository.
    ///
    /// A seal proves that the host once wrote a manifest; it does not prove
    /// the snapshot is still wanted. Without a host-held record, anyone who
    /// can write the repository can put back the sealed manifest and payloads
    /// of a snapshot that was pruned, and they verify again. With this list,
    /// every manifest read refuses a snapshot id that is not on it with
    /// an error for which [`BackupError::is_snapshot_not_admitted`] is true,
    /// whatever its seal says.
    ///
    /// Keep the record outside the repository. Add each snapshot id a backup
    /// or compaction returns, and remove the ids a
    /// [`crate::SnapshotDeletionObserver`] is told about. Writing a
    /// new snapshot does not need its id on the list; reading it back does.
    /// Calling this again replaces the list.
    #[must_use]
    pub fn with_known_snapshots(mut self, snapshot_ids: impl IntoIterator<Item = Uuid>) -> Self {
        self.known_snapshots = Some(snapshot_ids.into_iter().collect());
        self
    }

    /// Refuses the listed snapshots: the host's record of snapshots it
    /// deleted from this repository.
    ///
    /// This is the smaller record to keep when a full list of live snapshots
    /// (see [`Self::with_known_snapshots`]) is not practical: append, outside
    /// the repository, every id a [`crate::SnapshotDeletionObserver`] is told
    /// about. Every manifest read then refuses a listed snapshot (see
    /// [`BackupError::is_snapshot_not_admitted`]), and no new manifest is
    /// sealed under a listed id. It cannot refuse a snapshot the host never
    /// recorded as deleted. Calling this again adds to the list; both lists
    /// may be configured together.
    #[must_use]
    pub fn with_revoked_snapshots(mut self, snapshot_ids: impl IntoIterator<Item = Uuid>) -> Self {
        self.revoked_snapshots.extend(snapshot_ids);
        self
    }

    /// Whether the host's snapshot records admit `snapshot_id`: it is not
    /// revoked, and it is on the known-snapshot list when one is configured.
    #[must_use]
    pub fn admits_snapshot(&self, snapshot_id: Uuid) -> bool {
        self.check_snapshot_admitted(snapshot_id).is_ok()
    }

    pub(crate) fn check_snapshot_admitted(&self, snapshot_id: Uuid) -> Result<(), BackupError> {
        self.check_snapshot_not_revoked(snapshot_id)?;
        if self
            .known_snapshots
            .as_ref()
            .is_some_and(|known| !known.contains(&snapshot_id))
        {
            return Err(not_admitted(
                snapshot_id,
                "it is not in the host's known-snapshot record",
            ));
        }
        Ok(())
    }

    pub(crate) fn check_snapshot_not_revoked(&self, snapshot_id: Uuid) -> Result<(), BackupError> {
        if self.revoked_snapshots.contains(&snapshot_id) {
            return Err(not_admitted(snapshot_id, "the host revoked it"));
        }
        Ok(())
    }

    /// Pins the expected repository identity in host configuration. Required
    /// for format 3 sealing and verification. Retain this value outside the
    /// repository to detect replacement of its identity record.
    #[must_use]
    pub fn with_repository_identity(mut self, identity: Uuid) -> Self {
        self.repository_identity = Some(identity);
        self
    }

    pub(crate) fn require_repository_identity(&self) -> Result<Uuid, BackupError> {
        self.repository_identity.ok_or_else(|| BackupError::ManifestAuthenticationFailed {
            key: "repository-id".into(),
            reason: "host repository identity pin is required; initialize and retain its UUID outside the repository".into(),
        })
    }

    pub(crate) fn expected_repository_identity(&self) -> Option<Uuid> {
        self.repository_identity
    }

    pub(crate) fn check_repository_identity(&self, identity: Uuid) -> Result<(), BackupError> {
        if self
            .repository_identity
            .is_some_and(|expected| expected != identity)
        {
            return Err(BackupError::ManifestAuthenticationFailed {
                key: "repository-id".into(),
                reason: "repository identity differs from host pin".into(),
            });
        }
        Ok(())
    }

    /// Also accepts manifests sealed with a retired key, for key rotation.
    /// New manifests are always sealed with the current key.
    #[must_use]
    pub fn with_previous_key(mut self, key: ManifestKey) -> Self {
        self.previous_keys.push(key);
        self
    }

    /// Opts a registered key out of default-on manifest object-size ceilings,
    /// falling back to [`crate::BackupCapacityLimits::object_bytes`] for
    /// format-3 manifests sealed with `key`.
    ///
    /// Format-3 manifests written by `graphql-orm-backup` record measured
    /// object sizes, so authenticated verification, object restore, and
    /// compaction reads are capped at each entry's authenticated `size_bytes`
    /// by default (or `object_bytes` if smaller). Call this only for a key
    /// used to seal format-3 manifests directly through
    /// [`crate::authenticate_manifest`] with advisory or unmeasured object
    /// sizes. Register a retired key with [`Self::with_previous_key`] before
    /// opting it out, and retain the opt-out while historical manifests sealed
    /// under that key remain readable.
    ///
    /// Format-1 and format-2 manifests always use
    /// [`crate::BackupCapacityLimits::object_bytes`] and do not need this
    /// opt-out.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::InvalidManifestKey`] if `key` is neither the
    /// signing key nor a registered previous key.
    pub fn without_object_size_limits_for_key(
        mut self,
        key: &ManifestKey,
    ) -> Result<Self, BackupError> {
        let key_id = key.key_id();
        if !std::iter::once(&self.signing_key)
            .chain(&self.previous_keys)
            .any(|accepted| accepted.key_id() == key_id)
        {
            return Err(BackupError::InvalidManifestKey {
                reason: "object size limit opt-out requires a signing or previous manifest key"
                    .into(),
            });
        }
        self.advisory_object_size_keys.insert(key_id.to_owned());
        Ok(self)
    }

    /// Deprecated no-op: authenticated format-3 manifests now enforce recorded
    /// object-size ceilings by default.
    ///
    /// Remove calls to this method, or call
    /// [`Self::without_object_size_limits_for_key`] for a key that seals
    /// format-3 manifests with advisory or unmeasured sizes. Still validates
    /// that `key` is the signing key or a registered previous key.
    ///
    /// # Errors
    ///
    /// Returns [`BackupError::InvalidManifestKey`] if the key is neither the
    /// signing key nor a registered previous key.
    #[deprecated(
        since = "0.41.0",
        note = "authenticated format-3 manifests now enforce recorded object sizes by default; remove this call or use `without_object_size_limits_for_key` to opt a key out"
    )]
    pub fn with_object_size_limits_for_key(self, key: &ManifestKey) -> Result<Self, BackupError> {
        let key_id = key.key_id();
        if !std::iter::once(&self.signing_key)
            .chain(&self.previous_keys)
            .any(|accepted| accepted.key_id() == key_id)
        {
            return Err(BackupError::InvalidManifestKey {
                reason: "object size limits require a signing or previous manifest key".into(),
            });
        }
        Ok(self)
    }

    // Call only after authenticating the manifest and checking its repository binding.
    pub(crate) fn enforces_object_sizes(&self, manifest: &crate::BackupSnapshotManifest) -> bool {
        manifest.format_version == crate::BACKUP_FORMAT_VERSION
            && manifest
                .authentication
                .as_ref()
                .is_some_and(|seal| !self.advisory_object_size_keys.contains(&seal.key_id))
    }

    /// Selects how older unbound manifests are treated.
    #[must_use]
    pub fn with_legacy_manifest_policy(mut self, policy: LegacyManifestPolicy) -> Self {
        self.legacy = policy;
        self
    }

    /// Key id of the key that seals new manifests.
    #[must_use]
    pub fn key_id(&self) -> &str {
        self.signing_key.key_id()
    }

    /// Configured legacy-manifest policy.
    #[must_use]
    pub fn legacy_manifest_policy(&self) -> &LegacyManifestPolicy {
        &self.legacy
    }

    pub(crate) fn seal(&self, canonical: &[u8]) -> crate::ManifestMac {
        crate::ManifestMac {
            algorithm: crate::ManifestMacAlgorithm::HmacSha256,
            key_id: self.signing_key.key_id.clone(),
            repository_id: self.repository_identity,
            mac: hex(
                &repository_mac(&self.signing_key, canonical, self.repository_identity)
                    .finalize()
                    .into_bytes(),
            ),
        }
    }

    /// Verifies a seal in constant time with the key named by its key id.
    pub(crate) fn verify(&self, seal: &crate::ManifestMac, canonical: &[u8]) -> Result<(), String> {
        match seal.algorithm {
            crate::ManifestMacAlgorithm::HmacSha256 => {}
        }
        let key = std::iter::once(&self.signing_key)
            .chain(&self.previous_keys)
            .find(|key| key.key_id == seal.key_id)
            .ok_or_else(|| format!("sealed with unknown key id {}", seal.key_id))?;
        let tag = decode_hex(&seal.mac).ok_or_else(|| "malformed MAC".to_string())?;
        if let Some(identity) = seal.repository_id {
            self.check_repository_identity(identity)
                .map_err(|error| error.to_string())?;
        }
        repository_mac(key, canonical, seal.repository_id)
            .verify_slice(&tag)
            .map_err(|_| "MAC does not match manifest contents".to_string())
    }
}

fn not_admitted(snapshot_id: Uuid, why: &str) -> BackupError {
    BackupError::SnapshotNotAdmitted {
        snapshot_id,
        reason: why.to_string(),
    }
}

fn repository_mac(key: &ManifestKey, canonical: &[u8], identity: Option<Uuid>) -> HmacSha256 {
    if let Some(identity) = identity {
        let mut mac = key.mac(b"repository-bound/v3\n");
        mac.update(identity.as_bytes());
        mac.update(canonical);
        mac
    } else {
        key.mac(canonical)
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() != 64 || !crate::manifest::is_lower_hex(value) {
        return None;
    }
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_key_material_is_rejected() {
        let error = ManifestKey::from_bytes(&[7; MIN_MANIFEST_KEY_BYTES - 1])
            .expect_err("short key rejected");
        assert!(matches!(error, BackupError::InvalidManifestKey { .. }));
    }

    #[test]
    fn debug_output_omits_key_material() {
        let key = ManifestKey::from_bytes(&[7; 32]).expect("key");
        let debug = format!("{key:?}");
        assert!(debug.contains(key.key_id()));
        assert!(!debug.contains("mac_key"));
    }

    #[test]
    fn object_size_limit_opt_out_requires_a_registered_key() {
        let current = ManifestKey::from_bytes(&[1; 32]).expect("key");
        let previous = ManifestKey::from_bytes(&[2; 32]).expect("key");
        let authenticator = ManifestAuthenticator::new(current.clone());
        assert!(matches!(
            authenticator
                .clone()
                .without_object_size_limits_for_key(&previous),
            Err(BackupError::InvalidManifestKey { .. })
        ));
        let authenticator = authenticator
            .with_previous_key(previous.clone())
            .without_object_size_limits_for_key(&previous)
            .expect("registered previous key can opt out");
        assert!(
            !authenticator
                .advisory_object_size_keys
                .contains(current.key_id())
        );
        assert!(
            authenticator
                .advisory_object_size_keys
                .contains(previous.key_id())
        );
        let authenticator = authenticator
            .without_object_size_limits_for_key(&current)
            .expect("current signing key can opt out");
        assert!(
            authenticator
                .advisory_object_size_keys
                .contains(current.key_id())
        );
    }

    #[test]
    #[allow(deprecated)]
    fn deprecated_with_object_size_limits_for_key_is_a_validated_noop() {
        let current = ManifestKey::from_bytes(&[1; 32]).expect("key");
        let previous = ManifestKey::from_bytes(&[2; 32]).expect("key");
        let authenticator = ManifestAuthenticator::new(current.clone())
            .with_object_size_limits_for_key(&current)
            .expect("current key accepted");
        assert!(authenticator.advisory_object_size_keys.is_empty());
        assert!(matches!(
            authenticator
                .clone()
                .with_object_size_limits_for_key(&previous),
            Err(BackupError::InvalidManifestKey { .. })
        ));
        let authenticator = authenticator
            .with_previous_key(previous.clone())
            .with_object_size_limits_for_key(&previous)
            .expect("registered previous key accepted");
        assert!(authenticator.advisory_object_size_keys.is_empty());
    }

    #[test]
    fn seals_verify_only_under_the_sealing_key() {
        let current = ManifestKey::from_bytes(&[1; 32]).expect("key");
        let other = ManifestKey::from_bytes(&[2; 32]).expect("key");
        assert_ne!(current.key_id(), other.key_id());
        let seal = ManifestAuthenticator::new(current.clone()).seal(b"manifest");

        let verifier = ManifestAuthenticator::new(current.clone());
        verifier.verify(&seal, b"manifest").expect("valid seal");
        verifier
            .verify(&seal, b"manifest!")
            .expect_err("changed contents");
        ManifestAuthenticator::new(other.clone())
            .verify(&seal, b"manifest")
            .expect_err("unknown key id");
        ManifestAuthenticator::new(other)
            .with_previous_key(current)
            .verify(&seal, b"manifest")
            .expect("rotated key still verifies");
    }
}
