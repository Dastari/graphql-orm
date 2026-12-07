use super::super::*;
use super::scan_cursor::*;
use crate::graphql::pagination::*;
use std::time::Duration;

const ENTITY: &str = "Record";
const FINGERPRINT: &str = "scan:Record:rank asc, id asc";

fn caller_binding(subject: &str, tenant: &str) -> AuthorizedPageBinding {
    let auth_subject = crate::graphql::auth::AuthSubject::builder(subject)
        .tenant_id(tenant)
        .build();
    AuthorizedPageBinding::builder()
        .component("surface", "graphql")
        .component("subject", hash_scan_subject(&auth_subject))
        .component("ctx_auth", b"none")
        .component("auth", b"none")
        .component("system", b"none")
        .component("db_system", b"none")
        .component("host_ctx", b"none")
        .component("host_db", b"none")
        .component("host_query", b"none")
        .component("host_fn", b"none")
        .build()
        .unwrap()
}

fn position() -> Vec<KeysetValue> {
    vec![KeysetValue::Int(42), KeysetValue::String("row-42".into())]
}

fn assert_uniform_cursor_invalid(result: async_graphql::Result<Vec<KeysetValue>>, label: &str) {
    let error = result.unwrap_err();
    assert_eq!(error.message, "invalid cursor", "{label}: message");
    let extensions = error
        .extensions
        .as_ref()
        .expect("invalid cursor must include extensions");
    assert_eq!(
        serde_json::to_value(extensions).unwrap(),
        serde_json::json!({ "code": "CURSOR_INVALID" }),
        "{label}: extensions must match exact invalid-cursor shape without reason oracle"
    );
}

#[test]
fn scan_cursor_binds_caller_entity_and_filter_with_error_parity() {
    let config = AuthorizedScanConfig::new([7; 32], 4, 16);
    assert_eq!(config.cursor_ttl(), AUTHORIZED_SCAN_DEFAULT_CURSOR_TTL);
    assert_eq!(
        config.max_cursor_bytes(),
        AUTHORIZED_SCAN_DEFAULT_MAX_CURSOR_BYTES
    );
    let debug = format!("{config:?}");
    assert!(!debug.contains("7, 7"));

    let binding_a_t1 = caller_binding("principal-a", "tenant-1");
    let binding_b_t1 = caller_binding("principal-b", "tenant-1");
    let binding_a_t2 = caller_binding("principal-a", "tenant-2");

    let token = config
        .encode_at(&binding_a_t1, ENTITY, FINGERPRINT, position(), 1_000)
        .unwrap();
    assert!(token.starts_with("goms2.default."));

    assert_eq!(
        config
            .decode_at(&binding_a_t1, ENTITY, FINGERPRINT, 2, &token, 2_000)
            .unwrap(),
        position()
    );
    assert_uniform_cursor_invalid(
        config.decode_at(&binding_b_t1, ENTITY, FINGERPRINT, 2, &token, 2_000),
        "wrong principal",
    );
    assert_uniform_cursor_invalid(
        config.decode_at(&binding_a_t2, ENTITY, FINGERPRINT, 2, &token, 2_000),
        "wrong tenant",
    );
    assert_uniform_cursor_invalid(
        config.decode_at(&binding_a_t1, "OtherEntity", FINGERPRINT, 2, &token, 2_000),
        "wrong entity",
    );
    assert_uniform_cursor_invalid(
        config.decode_at(
            &binding_a_t1,
            ENTITY,
            "scan:Record:rank asc, id asc:filter-v1:deadbeef",
            2,
            &token,
            2_000,
        ),
        "wrong filter",
    );
    assert_uniform_cursor_invalid(
        config.decode_at(
            &binding_a_t1,
            ENTITY,
            FINGERPRINT,
            2,
            "goms1.00112233",
            2_000,
        ),
        "legacy goms1 cursor",
    );
    assert_uniform_cursor_invalid(
        config.decode_at(
            &binding_a_t1,
            ENTITY,
            FINGERPRINT,
            2,
            &token.replacen("goms2.", "gomp1.", 1),
            2_000,
        ),
        "page cursor prefix",
    );
}

#[test]
fn scan_cursor_enforces_exact_ttl_and_key_rotation_with_no_oracle() {
    let k1 =
        AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k1", [1; 32]).unwrap(), 4, 16)
            .unwrap()
            .with_cursor_ttl(Duration::from_millis(500))
            .unwrap();
    let binding = caller_binding("principal-a", "tenant-1");
    let token = k1
        .encode_at(&binding, ENTITY, FINGERPRINT, position(), 1_000)
        .unwrap();
    assert!(token.starts_with("goms2.k1."));

    // Exact TTL boundary: valid at expires_at - 1, refused at expires_at and beyond.
    assert_eq!(
        k1.decode_at(&binding, ENTITY, FINGERPRINT, 2, &token, 1_499)
            .unwrap(),
        position()
    );
    for now in [1_500, 9_999, u64::MAX] {
        assert_uniform_cursor_invalid(
            k1.decode_at(&binding, ENTITY, FINGERPRINT, 2, &token, now),
            "expired",
        );
    }

    // Rotation: k2 active, k1 accepted. Old k1 cursor decrypts; new cursors use k2.
    let rotating = AuthorizedScanConfig::with_keys(
        AuthorizedPageKeys::new("k2", [2; 32])
            .unwrap()
            .accepting("k1", [1; 32])
            .unwrap(),
        4,
        16,
    )
    .unwrap();
    assert_eq!(
        rotating
            .decode_at(&binding, ENTITY, FINGERPRINT, 2, &token, 1_200)
            .unwrap(),
        position()
    );
    let fresh = rotating
        .encode_at(&binding, ENTITY, FINGERPRINT, position(), 1_200)
        .unwrap();
    assert!(fresh.starts_with("goms2.k2."));
    // Relabelling key_id fails AAD verification.
    let relabelled = token.replacen("goms2.k1.", "goms2.k2.", 1);
    assert_uniform_cursor_invalid(
        rotating.decode_at(&binding, ENTITY, FINGERPRINT, 2, &relabelled, 1_200),
        "relabelled key id",
    );

    // After k1 is removed, k1 cursors fail identically to tampered/garbage/expired.
    let k2_only =
        AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k2", [2; 32]).unwrap(), 4, 16)
            .unwrap();
    assert_uniform_cursor_invalid(
        k2_only.decode_at(&binding, ENTITY, FINGERPRINT, 2, &token, 1_200),
        "removed key",
    );
    assert_eq!(
        k2_only
            .decode_at(&binding, ENTITY, FINGERPRINT, 2, &fresh, 1_200)
            .unwrap(),
        position()
    );

    // Rotating from the legacy single-key constructor (`AUTHORIZED_SCAN_DEFAULT_KEY_ID`)
    // accepts existing default-key cursors while sealing new ones under the new active key.
    let default_cfg = AuthorizedScanConfig::new([5; 32], 4, 16);
    let default_token = default_cfg
        .encode_at(&binding, ENTITY, FINGERPRINT, position(), 1_000)
        .unwrap();
    let rotated_from_default = AuthorizedScanConfig::with_keys(
        AuthorizedPageKeys::new("k2", [6; 32])
            .unwrap()
            .accepting(AUTHORIZED_SCAN_DEFAULT_KEY_ID, [5; 32])
            .unwrap(),
        4,
        16,
    )
    .unwrap();
    assert_eq!(
        rotated_from_default
            .decode_at(&binding, ENTITY, FINGERPRINT, 2, &default_token, 1_200)
            .unwrap(),
        position()
    );

    // Tampering any character in the sealed body is refused identically.
    let body_start = token.rfind('.').unwrap() + 1;
    for index in body_start..token.len() {
        let mut bytes = token.clone().into_bytes();
        bytes[index] = if bytes[index] == b'A' { b'B' } else { b'A' };
        assert_uniform_cursor_invalid(
            k1.decode_at(
                &binding,
                ENTITY,
                FINGERPRINT,
                2,
                std::str::from_utf8(&bytes).unwrap(),
                1_200,
            ),
            "tampered byte",
        );
    }

    // Validation bounds match AuthorizedPageConfig.
    assert_eq!(
        AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k1", [1; 32]).unwrap(), 0, 4)
            .unwrap_err(),
        AuthorizedPageConfigError::InvalidBound
    );
    assert_eq!(
        AuthorizedScanConfig::with_keys(AuthorizedPageKeys::new("k1", [1; 32]).unwrap(), 5, 4)
            .unwrap_err(),
        AuthorizedPageConfigError::InvalidBound
    );
    for bad_ttl in [
        Duration::ZERO,
        Duration::from_nanos(1),
        Duration::from_micros(999),
        AUTHORIZED_PAGE_CURSOR_TTL_CEILING + Duration::from_secs(1),
    ] {
        assert_eq!(
            k1.clone().with_cursor_ttl(bad_ttl).unwrap_err(),
            AuthorizedPageConfigError::InvalidBound
        );
    }
    assert_eq!(
        k1.clone().with_max_cursor_bytes(255).unwrap_err(),
        AuthorizedPageConfigError::InvalidBound
    );
    assert_eq!(
        k1.clone()
            .with_max_cursor_bytes(AUTHORIZED_PAGE_CURSOR_BYTES_CEILING + 1)
            .unwrap_err(),
        AuthorizedPageConfigError::InvalidBound
    );
}

#[test]
fn scan_identity_hash_separates_fields_presence_grants_and_host_bindings() {
    use crate::graphql::auth::{AuthSubject, SystemAccess};

    // Field boundary separation and None vs Some("").
    let a = AuthSubject::builder("ab").user_id("c").build();
    let b = AuthSubject::builder("a").user_id("bc").build();
    let c = AuthSubject::builder("ab").tenant_id("c").build();
    let empty_tenant = AuthSubject::builder("ab").tenant_id("").build();
    let no_tenant = AuthSubject::builder("ab").build();
    assert_ne!(hash_scan_subject(&a), hash_scan_subject(&b));
    assert_ne!(hash_scan_subject(&a), hash_scan_subject(&c));
    assert_ne!(
        hash_scan_subject(&empty_tenant),
        hash_scan_subject(&no_tenant)
    );

    // Roles and scopes are order-independent, deduplicated, and distinct from each other.
    let mut s1 = AuthSubject::new("alice");
    s1.roles = vec!["b".into(), "a".into(), "b".into()];
    s1.scopes = vec!["x".into(), "y".into()];
    let mut s2 = AuthSubject::new("alice");
    s2.roles = vec!["a".into(), "b".into()];
    s2.scopes = vec!["y".into(), "x".into(), "x".into()];
    s2.token_id = Some("refreshed-token".into());
    s2.session_id = Some("refreshed-session".into());
    s2.correlation_id = Some("new-correlation".into());
    assert_eq!(hash_scan_subject(&s1), hash_scan_subject(&s2));

    let mut swapped = AuthSubject::new("alice");
    swapped.roles = vec!["x".into(), "y".into()];
    swapped.scopes = vec!["a".into(), "b".into()];
    assert_ne!(hash_scan_subject(&s1), hash_scan_subject(&swapped));

    // DbAuthContext policy_version and grants participate while token/session/correlation do not.
    let mut d1 = DbAuthContext::from_parts(
        "alice",
        vec!["r2".into(), "r1".into()],
        vec!["s1".into()],
        Some("t1".into()),
    );
    d1.policy_version = Some("v1".into());
    let mut d2 = DbAuthContext::from_parts(
        "alice",
        vec!["r1".into(), "r2".into(), "r1".into()],
        vec!["s1".into()],
        Some("t1".into()),
    );
    d2.policy_version = Some("v1".into());
    d2.token_id = Some("tok-2".into());
    d2.session_id = Some("sess-2".into());
    d2.correlation_id = Some("corr-2".into());
    assert_eq!(hash_scan_db_auth(&d1), hash_scan_db_auth(&d2));

    let mut d3 = d2.clone();
    d3.policy_version = Some("v2".into());
    assert_ne!(hash_scan_db_auth(&d1), hash_scan_db_auth(&d3));

    // SystemAccess name and capabilities are order-independent and distinct.
    let sys1 = SystemAccess {
        name: "worker".into(),
        capabilities: vec!["b".into(), "a".into(), "b".into()],
    };
    let sys2 = SystemAccess::new("worker").with_capabilities(vec!["a".into(), "b".into()]);
    let sys3 = SystemAccess::new("worker").with_capabilities(vec!["a".into()]);
    assert_eq!(
        hash_scan_system_access(&sys1),
        hash_scan_system_access(&sys2)
    );
    assert_ne!(
        hash_scan_system_access(&sys1),
        hash_scan_system_access(&sys3)
    );

    // ScanCursorBinding redacts Debug and hashes even max-size AuthorizedPageBinding values.
    let max_binding =
        ScanCursorBinding::from_bytes([0x42; AUTHORIZED_PAGE_MAX_BINDING_BYTES]).unwrap();
    let other_binding =
        ScanCursorBinding::from_bytes([0x43; AUTHORIZED_PAGE_MAX_BINDING_BYTES]).unwrap();
    assert_eq!(format!("{max_binding:?}"), "ScanCursorBinding([redacted])");
    assert_ne!(
        hash_scan_host_binding(max_binding.binding()),
        hash_scan_host_binding(other_binding.binding())
    );
}
