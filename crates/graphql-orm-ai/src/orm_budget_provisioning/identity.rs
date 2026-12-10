use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Derived v8 ID of a deployment policy. Interactive policies use random v4
/// IDs, so provisioning can never address one.
pub(crate) fn deployment_budget_policy_id(
    actor: &str,
    scope_key: &str,
    principal_kind: Option<&str>,
    principal_subject: Option<&str>,
    interval_kind: &str,
) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/deployment-budget-policy/v1\0");
    for part in [
        actor,
        scope_key,
        principal_kind.unwrap_or(""),
        principal_subject.unwrap_or(""),
        interval_kind,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}
