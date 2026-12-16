use std::{sync::Arc, time::Duration};

use graphql_orm_storage::{
    BlobStore, DEFAULT_CAPACITY_OBSERVATION_TTL, LocalStorageBackend, StorageBackend,
    StorageCapacityInvalidationReason, StorageCapacitySemantics, StorageError, StorageService,
};
use time::OffsetDateTime;

#[cfg(unix)]
fn local_backend(path: &std::path::Path) -> LocalStorageBackend {
    LocalStorageBackend::new(path)
}

#[cfg(windows)]
fn local_backend(path: &std::path::Path) -> LocalStorageBackend {
    LocalStorageBackend::new_trusted_windows_root(path)
}

#[tokio::test]
async fn local_observe_capacity_reports_caller_available_space_and_exact_binding() {
    let dir = tempfile::tempdir().expect("tempdir");
    let backend = local_backend(dir.path());

    let observation = backend
        .observe_capacity()
        .await
        .expect("observe local capacity");

    assert_eq!(
        observation.semantics,
        StorageCapacitySemantics::CallerAvailableQuota
    );
    let available = observation
        .caller_available_bytes()
        .expect("available bytes");
    assert!(available > 0, "tempdir volume should have available space");
    assert_eq!(observation.available_bytes, Some(available));

    let total = observation.total_bytes.expect("total bytes");
    assert!(total >= available, "total={total} < available={available}");

    let physical_free = observation
        .physical_free_bytes
        .expect("physical free bytes");
    assert!(
        physical_free >= available,
        "physical_free={physical_free} < available={available}"
    );

    assert_eq!(observation.binding.backend, StorageBackend::Local);
    let canonical = std::fs::canonicalize(dir.path()).expect("canonicalize tempdir");
    assert!(
        observation
            .binding
            .destination
            .contains(canonical.to_string_lossy().as_ref()),
        "destination should contain canonical root: {}",
        observation.binding.destination
    );
    assert!(!observation.binding.account_identity.is_empty());
    assert!(observation.binding.placement_identity.is_some());
    assert_eq!(observation.binding.config_digest.len(), 64);

    let expires_at = observation
        .expires_at
        .expect("live local observation carries an expiry");
    assert!(expires_at > observation.observed_at);
    assert_eq!(
        observation.validate_for_target(
            &observation.binding,
            OffsetDateTime::now_utc(),
            DEFAULT_CAPACITY_OBSERVATION_TTL,
        ),
        Ok(())
    );

    // StorageService delegates cleanly to the underlying backend.
    let service = StorageService::new(Arc::new(backend));
    let service_obs = service
        .observe_capacity()
        .await
        .expect("service observe capacity");
    assert_eq!(service_obs.binding, observation.binding);
    assert_eq!(
        service_obs.semantics,
        StorageCapacitySemantics::CallerAvailableQuota
    );
}

#[tokio::test]
async fn local_capacity_binding_changes_when_root_or_config_changes() {
    let holder = tempfile::tempdir().expect("tempdir");
    let root_a = holder.path().join("dest-a");
    let root_b = holder.path().join("dest-b");
    std::fs::create_dir(&root_a).expect("create dest-a");
    std::fs::create_dir(&root_b).expect("create dest-b");

    let backend_a = local_backend(&root_a);
    let backend_a_dot = local_backend(&root_a.join("."));
    let backend_a_canonical = local_backend(&root_a).with_canonical_keys(true);
    let backend_b = local_backend(&root_b);

    let obs_a = backend_a.observe_capacity().await.expect("obs_a");
    let obs_a_dot = backend_a_dot.observe_capacity().await.expect("obs_a_dot");
    let obs_a_canonical = backend_a_canonical
        .observe_capacity()
        .await
        .expect("obs_a_canonical");
    let obs_b = backend_b.observe_capacity().await.expect("obs_b");

    // Non-canonical spelling of the exact same directory normalizes identically.
    assert_eq!(obs_a.binding, obs_a_dot.binding);

    // Distinct roots on the same volume produce distinct destination & digest.
    assert_ne!(obs_a.binding.destination, obs_b.binding.destination);
    assert_ne!(obs_a.binding.config_digest, obs_b.binding.config_digest);
    assert_eq!(
        obs_a.validate_for_target(&obs_b.binding, obs_a.observed_at, Duration::from_secs(30),),
        Err(StorageCapacityInvalidationReason::BindingMismatch)
    );

    // Changing backend configuration changes config_digest.
    assert_ne!(
        obs_a.binding.config_digest,
        obs_a_canonical.binding.config_digest
    );
}

#[tokio::test]
async fn local_observe_capacity_fails_closed_for_missing_root() {
    let holder = tempfile::tempdir().expect("tempdir");
    let missing = holder.path().join("does-not-exist");
    let backend = local_backend(&missing);

    let err = backend
        .observe_capacity()
        .await
        .expect_err("missing root must never fall back to parent filesystem");
    assert!(matches!(
        err,
        StorageError::Io { ref source, .. } if source.kind() == std::io::ErrorKind::NotFound
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn local_observe_capacity_refuses_symlink_root() {
    let real = tempfile::tempdir().expect("real tempdir");
    let holder = tempfile::tempdir().expect("holder tempdir");
    let link = holder.path().join("linked-root");
    std::os::unix::fs::symlink(real.path(), &link).expect("create symlink root");

    let backend = LocalStorageBackend::new(&link);
    let err = backend
        .observe_capacity()
        .await
        .expect_err("symlink root must be refused");
    assert!(
        matches!(
            err,
            StorageError::Io { ref source, .. } if source.kind() == std::io::ErrorKind::PermissionDenied
        ),
        "unexpected error for symlink root: {err:?}"
    );
    assert!(!err.is_retryable());
    assert!(!err.to_string().contains("linked-root"));
}

#[cfg(unix)]
#[tokio::test]
async fn local_capacity_binding_changes_when_root_directory_is_replaced_at_same_path() {
    let holder = tempfile::tempdir().expect("holder tempdir");
    let root = holder.path().join("active-root");
    let replacement = holder.path().join("replacement-root");
    let displaced = holder.path().join("displaced-root");
    std::fs::create_dir(&root).expect("create initial root");
    // Create the replacement before removing the original so the two directories
    // are guaranteed to have distinct inodes on the same filesystem.
    std::fs::create_dir(&replacement).expect("create replacement root");

    let backend = LocalStorageBackend::new(&root);
    let before = backend.observe_capacity().await.expect("observe initial");

    std::fs::rename(&root, &displaced).expect("move original root aside");
    std::fs::rename(&replacement, &root).expect("install replacement root");

    let after = backend
        .observe_capacity()
        .await
        .expect("observe replacement");

    assert_eq!(before.binding.destination, after.binding.destination);
    assert_ne!(
        before.binding.placement_identity,
        after.binding.placement_identity
    );
    assert_ne!(before.binding.config_digest, after.binding.config_digest);
    assert_eq!(
        before.validate_for_target(&after.binding, before.observed_at, Duration::from_secs(30)),
        Err(StorageCapacityInvalidationReason::BindingMismatch)
    );
}
