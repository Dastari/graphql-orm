use std::time::Duration;

use async_trait::async_trait;
use graphql_orm_storage::{
    BlobBody, BlobListPage, BlobMetadata, BlobPutOptions, BlobStore, BlobWriteOutcome,
    DEFAULT_CAPACITY_OBSERVATION_TTL, StorageBackend, StorageByteStream, StorageCapacityBinding,
    StorageCapacityInvalidationReason, StorageCapacityObservation, StorageCapacitySemantics,
    StorageError,
};
use time::OffsetDateTime;

/// Minimal custom `BlobStore` that intentionally does NOT override
/// `observe_capacity`, proving backwards compatibility.
struct MinimalCustomStore;

#[async_trait]
impl BlobStore for MinimalCustomStore {
    fn backend(&self) -> StorageBackend {
        StorageBackend::Local
    }

    async fn put_blob(
        &self,
        _key: &str,
        _body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<BlobWriteOutcome, StorageError> {
        Err(StorageError::UnsupportedOperation {
            operation: "put_blob".to_string(),
        })
    }

    async fn get_blob(&self, _key: &str) -> Result<BlobBody, StorageError> {
        Err(StorageError::UnsupportedOperation {
            operation: "get_blob".to_string(),
        })
    }

    async fn blob_exists(&self, _key: &str) -> Result<bool, StorageError> {
        Ok(false)
    }

    async fn head_blob(&self, _key: &str) -> Result<Option<BlobMetadata>, StorageError> {
        Ok(None)
    }

    async fn list_blobs_page(
        &self,
        _prefix: &str,
        _continuation: Option<String>,
        _limit: usize,
    ) -> Result<BlobListPage, StorageError> {
        Ok(BlobListPage::default())
    }

    async fn delete_blob(&self, _key: &str) -> Result<(), StorageError> {
        Ok(())
    }
}

#[tokio::test]
async fn minimal_custom_blob_store_defaults_to_unsupported_capacity() {
    let store = MinimalCustomStore;
    let observation = store
        .observe_capacity()
        .await
        .expect("default observe_capacity succeeds with Unsupported");

    assert_eq!(observation.semantics, StorageCapacitySemantics::Unsupported);
    assert!(observation.is_unsupported());
    assert!(!observation.is_bounded_available());
    assert!(!observation.is_provider_managed());
    assert!(!observation.is_unknown());
    assert_eq!(observation.available_bytes, None);
    assert_eq!(observation.caller_available_bytes(), None);
    assert_eq!(observation.total_bytes, None);
    assert_eq!(observation.physical_free_bytes, None);
    assert_eq!(observation.binding.backend, StorageBackend::Local);
    assert_eq!(observation.binding.config_digest.len(), 64);
}

#[test]
fn capacity_observation_validation_detects_binding_expiry_staleness_and_clock_skew() {
    let observed_at = OffsetDateTime::from_unix_timestamp(1_700_000_000).expect("timestamp");
    let binding_a = StorageCapacityBinding::new(
        StorageBackend::Local,
        "local:///srv/backups/a",
        "unix:euid=1000:egid=1000",
        Some("unix-fs:dev=1:fsid=2".to_string()),
        &[("canonical_keys", "false")],
    );
    let binding_b = StorageCapacityBinding::new(
        StorageBackend::Local,
        "local:///srv/backups/b",
        "unix:euid=1000:egid=1000",
        Some("unix-fs:dev=1:fsid=2".to_string()),
        &[("canonical_keys", "false")],
    );
    let binding_other_account = StorageCapacityBinding::new(
        StorageBackend::Local,
        "local:///srv/backups/a",
        "unix:euid=2000:egid=2000",
        Some("unix-fs:dev=1:fsid=2".to_string()),
        &[("canonical_keys", "false")],
    );
    let binding_other_config = StorageCapacityBinding::new(
        StorageBackend::Local,
        "local:///srv/backups/a",
        "unix:euid=1000:egid=1000",
        Some("unix-fs:dev=1:fsid=2".to_string()),
        &[("canonical_keys", "true")],
    );

    assert_ne!(binding_a.config_digest, binding_b.config_digest);
    assert_ne!(binding_a.config_digest, binding_other_account.config_digest);
    assert_ne!(binding_a.config_digest, binding_other_config.config_digest);

    let expires_at = observed_at + time::Duration::seconds(30);
    let observation = StorageCapacityObservation::caller_available(
        512 * 1024 * 1024,
        Some(4 * 1024 * 1024 * 1024),
        Some(2 * 1024 * 1024 * 1024),
        binding_a.clone(),
        observed_at,
        Some(expires_at),
    );

    assert_eq!(
        observation.caller_available_bytes(),
        Some(512 * 1024 * 1024)
    );
    assert_eq!(
        observation.physical_free_bytes,
        Some(2 * 1024 * 1024 * 1024)
    );
    assert_eq!(observation.total_bytes, Some(4 * 1024 * 1024 * 1024));
    assert!(observation.is_bounded_available());

    // Valid inside both declared TTL and caller max_age.
    assert_eq!(
        observation.validate_for_target(
            &binding_a,
            observed_at + time::Duration::seconds(5),
            Duration::from_secs(10),
        ),
        Ok(())
    );

    // Cross-destination, cross-account, and changed-config reuse fail closed.
    for mismatched in [&binding_b, &binding_other_account, &binding_other_config] {
        assert_eq!(
            observation.validate_for_target(
                mismatched,
                observed_at + time::Duration::seconds(1),
                DEFAULT_CAPACITY_OBSERVATION_TTL,
            ),
            Err(StorageCapacityInvalidationReason::BindingMismatch)
        );
    }

    // Stale relative to caller max_age even before declared expires_at.
    assert_eq!(
        observation.validate_for_target(
            &binding_a,
            observed_at + time::Duration::seconds(11),
            Duration::from_secs(10),
        ),
        Err(StorageCapacityInvalidationReason::Stale)
    );

    // Expired at/after declared expires_at even with a generous caller max_age.
    assert_eq!(
        observation.validate_for_target(&binding_a, expires_at, Duration::from_secs(120),),
        Err(StorageCapacityInvalidationReason::Expired)
    );

    // Clock skew (observation in the future relative to validation clock).
    assert_eq!(
        observation.validate_for_target(
            &binding_a,
            observed_at - time::Duration::seconds(1),
            Duration::from_secs(120),
        ),
        Err(StorageCapacityInvalidationReason::ClockSkew)
    );
}

#[test]
fn capacity_observation_stale_and_expired_boundaries_are_both_inclusive() {
    let observed_at = OffsetDateTime::from_unix_timestamp(1_700_000_000).expect("timestamp");
    let binding = StorageCapacityBinding::new(
        StorageBackend::Local,
        "local:///srv/backups/a",
        "unix:euid=1000:egid=1000",
        Some("unix-fs:dev=1:fsid=2:ino=3".to_string()),
        &[("canonical_keys", "false")],
    );
    let expires_at = observed_at + time::Duration::seconds(30);
    let observation = StorageCapacityObservation::caller_available(
        1024,
        Some(4096),
        Some(2048),
        binding.clone(),
        observed_at,
        Some(expires_at),
    );

    let max_age = Duration::from_secs(10);
    let just_before_stale =
        observed_at + time::Duration::seconds(10) - time::Duration::nanoseconds(1);
    let exact_stale = observed_at + time::Duration::seconds(10);

    assert!(!observation.is_stale_at(just_before_stale, max_age));
    assert_eq!(
        observation.validate_for_target(&binding, just_before_stale, max_age),
        Ok(())
    );

    // At age == max_age, Stale matches Expired by treating the boundary inclusively.
    assert!(observation.is_stale_at(exact_stale, max_age));
    assert_eq!(
        observation.validate_for_target(&binding, exact_stale, max_age),
        Err(StorageCapacityInvalidationReason::Stale)
    );

    let just_before_expiry = expires_at - time::Duration::nanoseconds(1);
    assert!(!observation.is_expired_at(just_before_expiry));
    assert_eq!(
        observation.validate_for_target(&binding, just_before_expiry, Duration::from_secs(60)),
        Ok(())
    );

    assert!(observation.is_expired_at(expires_at));
    assert!(observation.is_stale_at(expires_at, Duration::from_secs(60)));
    assert_eq!(
        observation.validate_for_target(&binding, expires_at, Duration::from_secs(60)),
        Err(StorageCapacityInvalidationReason::Expired)
    );
}

#[test]
fn non_bounded_semantics_never_report_caller_available_bytes() {
    let now = OffsetDateTime::from_unix_timestamp(1_700_000_000).expect("timestamp");
    let binding = StorageCapacityBinding::new(
        StorageBackend::S3,
        "s3:https://storage.example.test#bucket-a",
        "s3:access_key_id=AKIAEXAMPLE",
        Some("s3-region:us-east-1:path_style=true".to_string()),
        &[],
    );

    let provider_managed = StorageCapacityObservation::provider_managed(
        binding.clone(),
        now,
        Some(now + time::Duration::seconds(30)),
    );
    assert!(provider_managed.is_provider_managed());
    assert!(!provider_managed.is_bounded_available());
    assert_eq!(provider_managed.caller_available_bytes(), None);
    assert_eq!(provider_managed.available_bytes, None);

    let unknown = StorageCapacityObservation::unknown(
        binding.clone(),
        now,
        Some(now + time::Duration::seconds(30)),
    );
    assert!(unknown.is_unknown());
    assert!(!unknown.is_bounded_available());
    assert_eq!(unknown.caller_available_bytes(), None);
    assert_eq!(unknown.available_bytes, None);

    let unsupported = StorageCapacityObservation::unsupported(binding.clone(), now);
    assert!(unsupported.is_unsupported());
    assert!(!unsupported.is_bounded_available());
    assert_eq!(unsupported.caller_available_bytes(), None);
    assert_eq!(unsupported.available_bytes, None);

    let finite = StorageCapacityObservation::finite_provider_quota(
        10_000,
        Some(50_000),
        binding,
        now,
        Some(now + time::Duration::seconds(30)),
    );
    assert_eq!(
        finite.semantics,
        StorageCapacitySemantics::FiniteProviderQuota
    );
    assert!(finite.is_bounded_available());
    assert_eq!(finite.caller_available_bytes(), Some(10_000));
    assert_eq!(finite.total_bytes, Some(50_000));

    let encoded = serde_json::to_string(&finite).expect("serialize observation");
    let decoded: StorageCapacityObservation =
        serde_json::from_str(&encoded).expect("deserialize observation");
    assert_eq!(decoded, finite);
}

struct ConfigurableCapacityStore {
    observation: std::sync::Mutex<StorageCapacityObservation>,
}

#[async_trait]
impl BlobStore for ConfigurableCapacityStore {
    fn backend(&self) -> StorageBackend {
        self.observation.lock().expect("lock").binding.backend
    }

    async fn put_blob(
        &self,
        _key: &str,
        _body: StorageByteStream,
        _options: BlobPutOptions,
    ) -> Result<BlobWriteOutcome, StorageError> {
        Err(StorageError::UnsupportedOperation {
            operation: "put_blob".to_string(),
        })
    }

    async fn get_blob(&self, _key: &str) -> Result<BlobBody, StorageError> {
        Err(StorageError::UnsupportedOperation {
            operation: "get_blob".to_string(),
        })
    }

    async fn blob_exists(&self, _key: &str) -> Result<bool, StorageError> {
        Ok(false)
    }

    async fn head_blob(&self, _key: &str) -> Result<Option<BlobMetadata>, StorageError> {
        Ok(None)
    }

    async fn list_blobs_page(
        &self,
        _prefix: &str,
        _continuation: Option<String>,
        _limit: usize,
    ) -> Result<BlobListPage, StorageError> {
        Ok(BlobListPage::default())
    }

    async fn delete_blob(&self, _key: &str) -> Result<(), StorageError> {
        Ok(())
    }

    async fn observe_capacity(&self) -> Result<StorageCapacityObservation, StorageError> {
        Ok(self.observation.lock().expect("lock").clone())
    }
}

#[tokio::test]
async fn configurable_store_supports_revalidation_when_account_or_quota_changes() {
    let t0 = OffsetDateTime::from_unix_timestamp(1_700_000_000).expect("timestamp");
    let binding_v1 = StorageCapacityBinding::new(
        StorageBackend::Smb,
        "smb://storage.example.test:445/backups/repo-1",
        "smb:svc-a",
        Some("smb-server-guid:11111111-1111-4111-8111-111111111111".to_string()),
        &[("require_encryption", "true")],
    );
    let store = ConfigurableCapacityStore {
        observation: std::sync::Mutex::new(StorageCapacityObservation::caller_available(
            100 * 1024 * 1024,
            Some(1_000 * 1024 * 1024),
            Some(500 * 1024 * 1024),
            binding_v1.clone(),
            t0,
            Some(t0 + time::Duration::seconds(30)),
        )),
    };

    let cached = store.observe_capacity().await.expect("observe v1");
    assert_eq!(cached.caller_available_bytes(), Some(100 * 1024 * 1024));
    assert_eq!(cached.physical_free_bytes, Some(500 * 1024 * 1024));
    assert!(
        cached
            .validate_for_target(&binding_v1, t0, Duration::from_secs(30))
            .is_ok()
    );

    // Account change invalidates the cached observation before admission.
    let binding_v2 = StorageCapacityBinding::new(
        StorageBackend::Smb,
        "smb://storage.example.test:445/backups/repo-1",
        "smb:svc-b",
        Some("smb-server-guid:11111111-1111-4111-8111-111111111111".to_string()),
        &[("require_encryption", "true")],
    );
    assert_eq!(
        cached.validate_for_target(&binding_v2, t0, Duration::from_secs(30)),
        Err(StorageCapacityInvalidationReason::BindingMismatch)
    );

    // Revalidating against the store yields the new bound observation.
    *store.observation.lock().expect("lock") = StorageCapacityObservation::caller_available(
        25 * 1024 * 1024,
        Some(1_000 * 1024 * 1024),
        Some(500 * 1024 * 1024),
        binding_v2.clone(),
        t0 + time::Duration::seconds(5),
        Some(t0 + time::Duration::seconds(35)),
    );
    let refreshed = store.observe_capacity().await.expect("observe v2");
    assert_eq!(refreshed.caller_available_bytes(), Some(25 * 1024 * 1024));
    assert!(
        refreshed
            .validate_for_target(
                &binding_v2,
                t0 + time::Duration::seconds(5),
                Duration::from_secs(30)
            )
            .is_ok()
    );
}
