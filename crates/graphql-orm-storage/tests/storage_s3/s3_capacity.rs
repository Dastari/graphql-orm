use graphql_orm_storage::{
    BlobStore, S3CapacityMode, S3StorageBackend, S3StorageConfig, StorageBackend,
    StorageCapacitySemantics, StorageError, StorageProviderErrorKind,
};

fn base_s3_config() -> S3StorageConfig {
    S3StorageConfig {
        endpoint_url: "https://s3.example.test".to_string(),
        region: "eu-central-1".to_string(),
        bucket: "archive-bucket".to_string(),
        key_prefix: Some("backups/primary".to_string()),
        access_key_id: "AKIAEXAMPLEKEY1".to_string(),
        secret_access_key: "super-secret-s3-credential-value".into(),
        path_style: true,
    }
}

#[tokio::test]
async fn s3_observe_capacity_defaults_to_unsupported_with_exact_binding_and_no_secret_leak() {
    let backend = S3StorageBackend::new(base_s3_config());
    let observation = backend
        .observe_capacity()
        .await
        .expect("observe s3 capacity");

    assert_eq!(observation.semantics, StorageCapacitySemantics::Unsupported);
    assert!(observation.is_unsupported());
    assert!(!observation.is_bounded_available());
    assert_eq!(observation.available_bytes, None);
    assert_eq!(observation.caller_available_bytes(), None);
    assert_eq!(observation.total_bytes, None);
    assert_eq!(observation.physical_free_bytes, None);

    assert_eq!(observation.binding.backend, StorageBackend::S3);
    assert!(observation.binding.destination.contains("s3.example.test"));
    assert!(observation.binding.destination.contains("archive-bucket"));
    assert!(observation.binding.destination.contains("backups/primary"));
    assert_eq!(
        observation.binding.account_identity,
        "s3:access_key_id=AKIAEXAMPLEKEY1"
    );
    assert!(
        observation
            .binding
            .placement_identity
            .as_deref()
            .is_some_and(|placement| placement.contains("eu-central-1"))
    );

    let debug = format!("{observation:?}");
    let json = serde_json::to_string(&observation).expect("serialize observation");
    assert!(!debug.contains("super-secret-s3-credential-value"));
    assert!(!json.contains("super-secret-s3-credential-value"));
}

#[tokio::test]
async fn s3_observe_capacity_supports_explicit_provider_managed_opt_in() {
    let backend =
        S3StorageBackend::new(base_s3_config()).with_capacity_mode(S3CapacityMode::ProviderManaged);
    let observation = backend
        .observe_capacity()
        .await
        .expect("observe provider-managed s3 capacity");

    assert_eq!(
        observation.semantics,
        StorageCapacitySemantics::ProviderManaged
    );
    assert!(observation.is_provider_managed());
    assert!(!observation.is_bounded_available());
    assert_eq!(observation.available_bytes, None);
    assert_eq!(observation.caller_available_bytes(), None);
    assert_eq!(observation.total_bytes, None);
    assert_eq!(observation.physical_free_bytes, None);
}

#[tokio::test]
async fn s3_capacity_binding_changes_on_destination_account_or_config_and_ignores_secret() {
    let base_obs = S3StorageBackend::new(base_s3_config())
        .observe_capacity()
        .await
        .expect("base");

    // Rotating the secret key alone must not leak into or perturb config_digest.
    let mut rotated_secret = base_s3_config();
    rotated_secret.secret_access_key = "different-secret-value-never-hashed".into();
    let rotated_obs = S3StorageBackend::new(rotated_secret)
        .observe_capacity()
        .await
        .expect("rotated");
    assert_eq!(base_obs.binding, rotated_obs.binding);

    // Case and trailing-slash normalization produces the same binding.
    let mut mixed_case = base_s3_config();
    mixed_case.endpoint_url = "HTTPS://S3.Example.Test/".to_string();
    let mixed_case_obs = S3StorageBackend::new(mixed_case)
        .observe_capacity()
        .await
        .expect("normalized endpoint");
    assert_eq!(base_obs.binding, mixed_case_obs.binding);

    // Changing bucket, prefix, region, access key, path_style, endpoint, or mode changes binding.
    let mut other_bucket = base_s3_config();
    other_bucket.bucket = "other-bucket".to_string();
    let other_bucket_obs = S3StorageBackend::new(other_bucket)
        .observe_capacity()
        .await
        .expect("bucket");
    assert_ne!(base_obs.binding, other_bucket_obs.binding);

    let mut other_prefix = base_s3_config();
    other_prefix.key_prefix = Some("backups/secondary".to_string());
    let other_prefix_obs = S3StorageBackend::new(other_prefix)
        .observe_capacity()
        .await
        .expect("prefix");
    assert_ne!(base_obs.binding, other_prefix_obs.binding);

    let mut other_account = base_s3_config();
    other_account.access_key_id = "AKIAEXAMPLEKEY2".to_string();
    let other_account_obs = S3StorageBackend::new(other_account)
        .observe_capacity()
        .await
        .expect("account");
    assert_ne!(base_obs.binding, other_account_obs.binding);

    let mut other_region = base_s3_config();
    other_region.region = "us-west-2".to_string();
    let other_region_obs = S3StorageBackend::new(other_region)
        .observe_capacity()
        .await
        .expect("region");
    assert_ne!(base_obs.binding, other_region_obs.binding);

    let managed_obs = S3StorageBackend::new(base_s3_config())
        .with_capacity_mode(S3CapacityMode::ProviderManaged)
        .observe_capacity()
        .await
        .expect("managed");
    assert_ne!(
        base_obs.binding.config_digest,
        managed_obs.binding.config_digest
    );
}

#[tokio::test]
async fn s3_observe_capacity_enforces_transport_and_prefix_validation() {
    let mut plaintext = base_s3_config();
    plaintext.endpoint_url = "http://s3.example.test".to_string();
    let err = S3StorageBackend::new(plaintext.clone())
        .observe_capacity()
        .await
        .expect_err("plaintext http should fail closed");
    assert!(matches!(
        err,
        StorageError::RemoteProvider {
            kind: StorageProviderErrorKind::SecurityNegotiation,
            ..
        }
    ));

    // Explicitly opting into insecure HTTP allows observation.
    let allowed = S3StorageBackend::new(plaintext)
        .with_allow_insecure_http(true)
        .observe_capacity()
        .await
        .expect("insecure http opt-in");
    assert_eq!(allowed.semantics, StorageCapacitySemantics::Unsupported);

    // Invalid key prefix fails closed.
    let mut bad_prefix = base_s3_config();
    bad_prefix.key_prefix = Some("../escape".to_string());
    let err = S3StorageBackend::new(bad_prefix)
        .observe_capacity()
        .await
        .expect_err("invalid key prefix must fail closed");
    assert!(matches!(err, StorageError::InvalidStorageKey { .. }));
}

#[tokio::test]
async fn s3_observe_capacity_rejects_endpoint_userinfo_query_and_fragment() {
    let cases = [
        (
            "https://embedded-user:embedded-pass@s3.example.com",
            "embedded-pass",
        ),
        ("https://u:pa/ss@s3.example.com", "pa/ss"),
        ("https://u:80/ss@s3.example.com", "ss@"),
        ("https://@s3.example.com", "@"),
        ("https://s3.example.com?query=1", "query=1"),
        (
            "https://s3.example.com/base?X-Amz-Security-Token=secret-token",
            "secret-token",
        ),
        ("https://s3.example.com#frag", "#frag"),
        ("https://s3.example.com/base#secret-frag", "secret-frag"),
    ];

    for (endpoint_url, sensitive_fragment) in cases {
        let mut config = base_s3_config();
        config.endpoint_url = endpoint_url.to_string();
        let err = S3StorageBackend::new(config)
            .observe_capacity()
            .await
            .expect_err(&format!("unsafe endpoint must fail closed: {endpoint_url}"));
        assert!(
            !err.is_retryable(),
            "endpoint rejection should be permanent for {endpoint_url}: {err:?}"
        );
        let display = err.to_string();
        let debug = format!("{err:?}");
        assert!(
            !display.contains(sensitive_fragment),
            "error display leaked {sensitive_fragment:?} for {endpoint_url}: {display}"
        );
        assert!(
            !debug.contains(sensitive_fragment),
            "error debug leaked {sensitive_fragment:?} for {endpoint_url}: {debug}"
        );
    }
}
