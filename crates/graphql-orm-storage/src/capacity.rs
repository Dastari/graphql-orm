//! Read-only destination capacity observations bound to an exact storage
//! destination, account, placement, and configuration.
//!
//! Provider capacity reported here is strictly separate from any consuming
//! service's own quota or active reservations. Consuming services must subtract
//! their own active reservations independently and enforce a finite
//! service-owned quota even when a provider reports
//! [`StorageCapacitySemantics::ProviderManaged`].

use std::{fmt, time::Duration};

use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::StorageBackend;

/// Default validity window attached to live capacity observations (30 seconds).
///
/// Consuming services may enforce a shorter maximum age via
/// [`StorageCapacityObservation::validate_for_target`] and must revalidate by
/// calling [`BlobStore::observe_capacity`](crate::BlobStore::observe_capacity)
/// whenever an observation expires, becomes stale, or no longer matches the
/// destination/account binding.
pub const DEFAULT_CAPACITY_OBSERVATION_TTL: Duration = Duration::from_secs(30);

const BINDING_DIGEST_DOMAIN: &[u8] = b"graphql-orm-storage:capacity-binding:v1\0";

/// Semantics classifying how to interpret a [`StorageCapacityObservation`].
///
/// Consuming services must distinguish bounded caller-available byte capacity
/// from provider-managed, unknown, and unsupported states:
///
/// - [`Self::CallerAvailableQuota`] and [`Self::FiniteProviderQuota`] carry a
///   finite caller-available byte count in
///   [`StorageCapacityObservation::available_bytes`].
/// - [`Self::ProviderManaged`] indicates that the provider manages physical
///   capacity without exposing a physical byte-capacity API. It is **not** an
///   unlimited reservation grant; callers must still enforce a finite
///   service-owned quota and account for active reservations separately.
/// - [`Self::Unknown`] and [`Self::Unsupported`] fail closed and must never be
///   treated as unlimited capacity.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum StorageCapacitySemantics {
    /// Caller-available space on a bounded filesystem or share, kept distinct
    /// from physical volume free space ([`StorageCapacityObservation::physical_free_bytes`])
    /// when reserved blocks or provider-reported quotas apply.
    ///
    /// Backend fidelity depends on what the underlying OS or protocol exposes:
    /// - **Unix (`LocalStorageBackend`):** Queries `fstatvfs` (`f_bavail * f_frsize`,
    ///   with `f_bsize` fallback only when `f_frsize == 0`), which reports
    ///   non-privileged filesystem free space excluding root-reserved blocks
    ///   (distinct from `f_bfree`), plus any project or network-filesystem quota
    ///   reflected by `f_bavail`. It does **not** query per-user or per-group
    ///   Linux `quotactl` disk quotas; hosts relying on OS user/group disk
    ///   quotas rather than filesystem reserve limits must not treat `f_bavail`
    ///   as a user-quota ceiling.
    /// - **Windows (`LocalStorageBackend`):** Queries `GetDiskFreeSpaceExW`
    ///   (`lpFreeBytesAvailableToCaller`), which reports caller-available bytes
    ///   including NTFS per-user quotas when enabled on the volume.
    /// - **Native SMB (`SmbStorageBackend`):** Queries
    ///   `FileFsFullSizeInformation` (`caller_available_allocation_units`),
    ///   distinct from `actual_available_allocation_units`.
    CallerAvailableQuota,
    /// Finite provider-enforced capacity quota observed for the bound
    /// destination and account.
    FiniteProviderQuota,
    /// Provider manages physical storage without exposing a physical
    /// byte-capacity API. Requires a finite service-owned quota for admission.
    ProviderManaged,
    /// Capacity could not be determined safely; must never be treated as
    /// unlimited.
    Unknown,
    /// The backend or custom store does not support capacity observation; must
    /// never be treated as unlimited.
    Unsupported,
}

/// Why a cached [`StorageCapacityObservation`] is no longer valid for admission
/// against a target destination and account.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum StorageCapacityInvalidationReason {
    /// The observation's backend, destination, account, placement, or
    /// configuration digest does not match the target.
    BindingMismatch,
    /// The observation's declared [`StorageCapacityObservation::expires_at`]
    /// deadline has been reached or passed.
    Expired,
    /// The observation has reached or exceeded the caller's maximum accepted age.
    Stale,
    /// The observation timestamp lies in the future relative to the validation
    /// clock.
    ClockSkew,
}

impl fmt::Display for StorageCapacityInvalidationReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BindingMismatch => formatter.write_str(
                "capacity observation binding does not match target destination or account",
            ),
            Self::Expired => formatter.write_str("capacity observation has expired"),
            Self::Stale => formatter.write_str("capacity observation exceeds maximum accepted age"),
            Self::ClockSkew => {
                formatter.write_str("capacity observation timestamp is in the future")
            }
        }
    }
}

impl std::error::Error for StorageCapacityInvalidationReason {}

/// Redaction-safe identity binding a capacity observation to one exact
/// destination, account, placement, and backend configuration.
///
/// No secret material (passwords, secret access keys, session tokens, or raw
/// credentials) is stored in any field or hashed into [`Self::config_digest`].
#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct StorageCapacityBinding {
    /// Storage backend that produced the observation.
    pub backend: StorageBackend,
    /// Exact normalized destination descriptor (for example, canonical local
    /// root, SMB server/port/share/prefix, or S3 endpoint/bucket/prefix).
    pub destination: String,
    /// Canonical non-secret account or principal identifier.
    pub account_identity: String,
    /// Observed volume, filesystem, server GUID, or region/placement identity,
    /// when available.
    pub placement_identity: Option<String>,
    /// Lowercase hexadecimal SHA-256 digest over domain-separated,
    /// length-prefixed non-secret binding fields and backend configuration.
    pub config_digest: String,
}

impl StorageCapacityBinding {
    /// Constructs a binding and computes its domain-separated
    /// [`Self::config_digest`] from non-secret destination, account, placement,
    /// and configuration attributes.
    ///
    /// Callers must pass only non-secret attributes; never pass passwords,
    /// secret access keys, or tokens into `account_identity` or
    /// `config_attributes`.
    #[must_use]
    pub fn new(
        backend: StorageBackend,
        destination: impl Into<String>,
        account_identity: impl Into<String>,
        placement_identity: Option<String>,
        config_attributes: &[(&str, &str)],
    ) -> Self {
        let destination = destination.into();
        let account_identity = account_identity.into();
        let config_digest = compute_binding_digest(
            backend,
            &destination,
            &account_identity,
            placement_identity.as_deref(),
            config_attributes,
        );
        Self {
            backend,
            destination,
            account_identity,
            placement_identity,
            config_digest,
        }
    }

    /// Constructs an unbound descriptor for custom [`BlobStore`](crate::BlobStore)
    /// implementations that rely on the default unsupported
    /// [`observe_capacity`](crate::BlobStore::observe_capacity) method.
    #[must_use]
    pub fn unbound(backend: StorageBackend) -> Self {
        Self::new(
            backend,
            format!("unbound:{}", backend.as_str()),
            "unbound",
            None,
            &[("bound", "false")],
        )
    }
}

/// Read-only capacity observation bound to an exact storage destination and
/// account.
///
/// Provider/account availability reported here is strictly separate from any
/// caller-owned service quota or active reservations. Consuming services must
/// subtract active reservations and enforce finite service quotas
/// independently.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct StorageCapacityObservation {
    /// Capacity semantics classifying how to interpret this observation.
    pub semantics: StorageCapacitySemantics,
    /// Caller-available bytes for bounded observations
    /// ([`StorageCapacitySemantics::CallerAvailableQuota`] or
    /// [`StorageCapacitySemantics::FiniteProviderQuota`]).
    ///
    /// Always `None` for [`StorageCapacitySemantics::ProviderManaged`],
    /// [`StorageCapacitySemantics::Unknown`], and
    /// [`StorageCapacitySemantics::Unsupported`]. Never silently substitutes
    /// physical volume free bytes when caller-available quota is distinct.
    pub available_bytes: Option<u64>,
    /// Total capacity in bytes of the volume, share, or quota, when observable.
    pub total_bytes: Option<u64>,
    /// Physical or actual free bytes on the underlying volume or share, kept
    /// distinct from [`Self::available_bytes`] when observable.
    pub physical_free_bytes: Option<u64>,
    /// Exact destination, account, placement, and configuration binding.
    pub binding: StorageCapacityBinding,
    /// UTC timestamp when the observation was captured.
    pub observed_at: OffsetDateTime,
    /// Optional UTC expiry timestamp after which the observation must be
    /// revalidated before admission.
    pub expires_at: Option<OffsetDateTime>,
}

impl StorageCapacityObservation {
    /// Creates a bounded caller-available filesystem or share capacity
    /// observation.
    #[must_use]
    pub fn caller_available(
        available_bytes: u64,
        total_bytes: Option<u64>,
        physical_free_bytes: Option<u64>,
        binding: StorageCapacityBinding,
        observed_at: OffsetDateTime,
        expires_at: Option<OffsetDateTime>,
    ) -> Self {
        Self {
            semantics: StorageCapacitySemantics::CallerAvailableQuota,
            available_bytes: Some(available_bytes),
            total_bytes,
            physical_free_bytes,
            binding,
            observed_at,
            expires_at,
        }
    }

    /// Creates a bounded finite provider-quota capacity observation.
    #[must_use]
    pub fn finite_provider_quota(
        available_bytes: u64,
        total_bytes: Option<u64>,
        binding: StorageCapacityBinding,
        observed_at: OffsetDateTime,
        expires_at: Option<OffsetDateTime>,
    ) -> Self {
        Self {
            semantics: StorageCapacitySemantics::FiniteProviderQuota,
            available_bytes: Some(available_bytes),
            total_bytes,
            physical_free_bytes: None,
            binding,
            observed_at,
            expires_at,
        }
    }

    /// Creates a provider-managed capacity observation with no physical byte
    /// count.
    ///
    /// Consuming services must still enforce a finite service-owned quota and
    /// never treat this state as an unlimited reservation grant.
    #[must_use]
    pub fn provider_managed(
        binding: StorageCapacityBinding,
        observed_at: OffsetDateTime,
        expires_at: Option<OffsetDateTime>,
    ) -> Self {
        Self {
            semantics: StorageCapacitySemantics::ProviderManaged,
            available_bytes: None,
            total_bytes: None,
            physical_free_bytes: None,
            binding,
            observed_at,
            expires_at,
        }
    }

    /// Creates an explicit [`StorageCapacitySemantics::Unknown`] observation.
    ///
    /// Unknown capacity must never be treated as unlimited.
    #[must_use]
    pub fn unknown(
        binding: StorageCapacityBinding,
        observed_at: OffsetDateTime,
        expires_at: Option<OffsetDateTime>,
    ) -> Self {
        Self {
            semantics: StorageCapacitySemantics::Unknown,
            available_bytes: None,
            total_bytes: None,
            physical_free_bytes: None,
            binding,
            observed_at,
            expires_at,
        }
    }

    /// Creates an explicit [`StorageCapacitySemantics::Unsupported`]
    /// observation.
    ///
    /// Unsupported capacity must never be treated as unlimited.
    #[must_use]
    pub fn unsupported(binding: StorageCapacityBinding, observed_at: OffsetDateTime) -> Self {
        Self {
            semantics: StorageCapacitySemantics::Unsupported,
            available_bytes: None,
            total_bytes: None,
            physical_free_bytes: None,
            binding,
            observed_at,
            expires_at: None,
        }
    }

    /// Overrides [`Self::expires_at`] and returns the updated observation.
    #[must_use]
    pub const fn with_expires_at(mut self, expires_at: Option<OffsetDateTime>) -> Self {
        self.expires_at = expires_at;
        self
    }

    /// Returns caller-available bytes strictly for bounded observations
    /// ([`StorageCapacitySemantics::CallerAvailableQuota`] or
    /// [`StorageCapacitySemantics::FiniteProviderQuota`]).
    ///
    /// Always returns `None` for [`StorageCapacitySemantics::ProviderManaged`],
    /// [`StorageCapacitySemantics::Unknown`], and
    /// [`StorageCapacitySemantics::Unsupported`].
    #[must_use]
    pub const fn caller_available_bytes(&self) -> Option<u64> {
        match self.semantics {
            StorageCapacitySemantics::CallerAvailableQuota
            | StorageCapacitySemantics::FiniteProviderQuota => self.available_bytes,
            StorageCapacitySemantics::ProviderManaged
            | StorageCapacitySemantics::Unknown
            | StorageCapacitySemantics::Unsupported => None,
        }
    }

    /// Returns `true` when this observation carries a bounded caller-available
    /// byte count.
    #[must_use]
    pub const fn is_bounded_available(&self) -> bool {
        self.caller_available_bytes().is_some()
    }

    /// Returns `true` when [`Self::semantics`] is
    /// [`StorageCapacitySemantics::ProviderManaged`].
    #[must_use]
    pub const fn is_provider_managed(&self) -> bool {
        matches!(self.semantics, StorageCapacitySemantics::ProviderManaged)
    }

    /// Returns `true` when [`Self::semantics`] is
    /// [`StorageCapacitySemantics::Unknown`].
    #[must_use]
    pub const fn is_unknown(&self) -> bool {
        matches!(self.semantics, StorageCapacitySemantics::Unknown)
    }

    /// Returns `true` when [`Self::semantics`] is
    /// [`StorageCapacitySemantics::Unsupported`].
    #[must_use]
    pub const fn is_unsupported(&self) -> bool {
        matches!(self.semantics, StorageCapacitySemantics::Unsupported)
    }

    /// Returns `true` when this observation is bound to the exact `expected`
    /// destination, account, placement, and configuration.
    #[must_use]
    pub fn matches_binding(&self, expected: &StorageCapacityBinding) -> bool {
        self.binding == *expected
    }

    /// Returns `true` when [`Self::expires_at`] is set and `now` is at or past
    /// that deadline.
    #[must_use]
    pub fn is_expired_at(&self, now: OffsetDateTime) -> bool {
        self.expires_at.is_some_and(|expires_at| now >= expires_at)
    }

    /// Returns `true` when this observation is expired, has reached or
    /// exceeded `max_age`, or lies in the future relative to `now`.
    #[must_use]
    pub fn is_stale_at(&self, now: OffsetDateTime, max_age: Duration) -> bool {
        if now < self.observed_at || self.is_expired_at(now) {
            return true;
        }
        let max_age = time::Duration::try_from(max_age).unwrap_or(time::Duration::MAX);
        (now - self.observed_at) >= max_age
    }

    /// Validates that this cached observation still applies to `expected` at
    /// `now` within `max_age`.
    ///
    /// On any error, the caller must discard the cached observation and
    /// revalidate by calling
    /// [`BlobStore::observe_capacity`](crate::BlobStore::observe_capacity).
    ///
    /// # Errors
    ///
    /// Returns [`StorageCapacityInvalidationReason`] identifying why the
    /// observation cannot be reused.
    pub fn validate_for_target(
        &self,
        expected: &StorageCapacityBinding,
        now: OffsetDateTime,
        max_age: Duration,
    ) -> Result<(), StorageCapacityInvalidationReason> {
        if !self.matches_binding(expected) {
            return Err(StorageCapacityInvalidationReason::BindingMismatch);
        }
        if now < self.observed_at {
            return Err(StorageCapacityInvalidationReason::ClockSkew);
        }
        if self.is_expired_at(now) {
            return Err(StorageCapacityInvalidationReason::Expired);
        }
        let max_age = time::Duration::try_from(max_age).unwrap_or(time::Duration::MAX);
        if (now - self.observed_at) >= max_age {
            return Err(StorageCapacityInvalidationReason::Stale);
        }
        Ok(())
    }
}

/// Computes the default expiry timestamp from `observed_at` using
/// [`DEFAULT_CAPACITY_OBSERVATION_TTL`].
#[cfg(any(feature = "local", feature = "s3", feature = "smb"))]
pub(crate) fn default_expires_at(observed_at: OffsetDateTime) -> OffsetDateTime {
    let ttl = time::Duration::try_from(DEFAULT_CAPACITY_OBSERVATION_TTL)
        .unwrap_or(time::Duration::seconds(30));
    observed_at + ttl
}

/// Validates basic consistency invariants on provider-reported byte counts so
/// impossible observations fail closed rather than being clamped or fabricated.
#[cfg(any(feature = "local", feature = "smb", test))]
pub(crate) fn validate_reported_capacity_bytes(
    available_bytes: u64,
    total_bytes: u64,
    physical_free_bytes: u64,
) -> Result<(), &'static str> {
    if available_bytes > total_bytes {
        return Err("reported caller-available capacity exceeds total capacity");
    }
    if physical_free_bytes > total_bytes {
        return Err("reported physical free capacity exceeds total capacity");
    }
    Ok(())
}

fn update_len_prefixed(hasher: &mut Sha256, value: &[u8]) {
    let len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(len.to_be_bytes());
    hasher.update(value);
}

fn compute_binding_digest(
    backend: StorageBackend,
    destination: &str,
    account_identity: &str,
    placement_identity: Option<&str>,
    config_attributes: &[(&str, &str)],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(BINDING_DIGEST_DOMAIN);
    update_len_prefixed(&mut hasher, backend.as_str().as_bytes());
    update_len_prefixed(&mut hasher, destination.as_bytes());
    update_len_prefixed(&mut hasher, account_identity.as_bytes());
    match placement_identity {
        Some(placement) => {
            hasher.update([1_u8]);
            update_len_prefixed(&mut hasher, placement.as_bytes());
        }
        None => hasher.update([0_u8]),
    }
    let attr_count = u64::try_from(config_attributes.len()).unwrap_or(u64::MAX);
    hasher.update(attr_count.to_be_bytes());
    for (key, value) in config_attributes {
        update_len_prefixed(&mut hasher, key.as_bytes());
        update_len_prefixed(&mut hasher, value.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::validate_reported_capacity_bytes;

    #[test]
    fn validate_reported_capacity_bytes_accepts_consistent_counts_and_rejects_excesses() {
        assert_eq!(validate_reported_capacity_bytes(0, 0, 0), Ok(()));
        assert_eq!(validate_reported_capacity_bytes(100, 1_000, 250), Ok(()));
        assert_eq!(
            validate_reported_capacity_bytes(1_000, 1_000, 1_000),
            Ok(())
        );

        assert!(validate_reported_capacity_bytes(1_001, 1_000, 500).is_err());
        assert!(validate_reported_capacity_bytes(500, 1_000, 1_001).is_err());
    }
}
