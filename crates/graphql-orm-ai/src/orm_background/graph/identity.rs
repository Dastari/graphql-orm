//! Submission identity hashing, status formatting, and query filter helpers.

use graphql_orm::graphql::filters::StringFilter;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistence::AiProviderBackgroundSubmissionRecordWhereInput;

pub(in crate::orm_background) const fn background_status_value(
    status: crate::ProviderBackgroundStatus,
) -> &'static str {
    match status {
        crate::ProviderBackgroundStatus::Queued => "queued",
        crate::ProviderBackgroundStatus::InProgress => "in_progress",
        crate::ProviderBackgroundStatus::Completed => "completed",
        crate::ProviderBackgroundStatus::Failed => "failed",
        crate::ProviderBackgroundStatus::Incomplete => "incomplete",
        crate::ProviderBackgroundStatus::Cancelled => "cancelled",
    }
}

pub(in crate::orm_background) fn exact_background_state(
    state: &str,
) -> AiProviderBackgroundSubmissionRecordWhereInput {
    AiProviderBackgroundSubmissionRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
pub(in crate::orm_background) fn submission_identity_from_parts(
    run_id: Uuid,
    attempt_id: Uuid,
    lease_generation: i64,
    provider_profile_id: &str,
    provider_model: &str,
    request_hash: &str,
    budget_reservation_id: Uuid,
    egress_manifest_hash: &str,
) -> (String, Uuid) {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai/provider-background-submission/v1\0");
    hasher.update(run_id.as_bytes());
    hasher.update(attempt_id.as_bytes());
    hasher.update(lease_generation.to_be_bytes());
    hasher.update(provider_profile_id.as_bytes());
    hasher.update([0]);
    hasher.update(provider_model.as_bytes());
    hasher.update([0]);
    hasher.update(request_hash.as_bytes());
    hasher.update(budget_reservation_id.as_bytes());
    hasher.update(egress_manifest_hash.as_bytes());
    let digest = hasher.finalize();
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    (hex::encode(digest), Uuid::from_bytes(id))
}

pub(in crate::orm_background) fn valid_response_id(value: &str) -> bool {
    value.starts_with("resp_")
        && (6..=200).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(in crate::orm_background) fn valid_provider_status(value: &str) -> bool {
    matches!(
        value,
        "queued" | "in_progress" | "completed" | "failed" | "incomplete" | "cancelled"
    )
}
