//! Webhook receipt query filters and deterministic ordering for background runs.

use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::OrderDirection;
use uuid::Uuid;

use crate::persistence::{
    AiProviderBackgroundSubmissionRecord, AiProviderWebhookReceiptRecordOrderByInput,
    AiProviderWebhookReceiptRecordWhereInput,
};

pub(in crate::orm_background) fn background_receipt_filter(
    submission: &AiProviderBackgroundSubmissionRecord,
    provider_response_id: &str,
    state: &str,
    run_id: Option<Uuid>,
    attempt_id: Option<Uuid>,
) -> AiProviderWebhookReceiptRecordWhereInput {
    AiProviderWebhookReceiptRecordWhereInput {
        provider_kind: Some(StringFilter {
            eq: Some("openai".to_owned()),
            ..Default::default()
        }),
        provider_profile_id: Some(StringFilter {
            eq: Some(submission.provider_profile_id.clone()),
            ..Default::default()
        }),
        provider_response_id: Some(StringFilter {
            eq: Some(provider_response_id.to_owned()),
            ..Default::default()
        }),
        run_id: run_id.map(|run_id| UuidFilter {
            eq: Some(run_id),
            ..Default::default()
        }),
        attempt_id: attempt_id.map(|attempt_id| UuidFilter {
            eq: Some(attempt_id),
            ..Default::default()
        }),
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub(super) fn background_receipt_order() -> AiProviderWebhookReceiptRecordOrderByInput {
    AiProviderWebhookReceiptRecordOrderByInput {
        received_at: Some(OrderDirection::Asc),
        provider_event_id: Some(OrderDirection::Asc),
        id: Some(OrderDirection::Asc),
    }
}
