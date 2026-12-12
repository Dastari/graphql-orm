//! Transactional usage-entry lookup and pricing-derived cache-savings helpers.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiBudgetReservationRecord, AiPricingPolicyRecord, AiPricingPolicyRecordWhereInput,
    AiUsageEntryRecord, AiUsageEntryRecordWhereInput,
};
use crate::{AiScope, AiUsageRecordingDetails};

pub(super) async fn existing_usage_matches_details(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    budget_reservation_id: Uuid,
    details: &AiUsageRecordingDetails,
) -> Result<bool, OrmPublicError> {
    let rows = tx
        .query::<AiUsageEntryRecord>()
        .filter(AiUsageEntryRecordWhereInput {
            budget_reservation_id: Some(UuidFilter {
                eq: Some(budget_reservation_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let [entry] = rows.as_slice() else {
        return Ok(false);
    };
    let Ok(expected_cache_write) = i64::try_from(details.cache_write_input_tokens) else {
        return Ok(false);
    };
    let Ok(expected_reasoning) = i64::try_from(details.reasoning_output_tokens) else {
        return Ok(false);
    };
    let expected_harness = details.harness_kind.as_ref().map(|kind| kind.as_str());
    let expected_instance = details.provider_instance_id.as_ref().map(|id| id.as_str());
    let savings_match = match details.cache_savings_microunits {
        None => true,
        Some(explicit) => i64::try_from(explicit)
            .ok()
            .is_some_and(|expected| entry.cache_savings_microunits == Some(expected)),
    };
    Ok(entry.cache_write_input_tokens == expected_cache_write
        && entry.reasoning_output_tokens == expected_reasoning
        && entry.harness_kind.as_deref() == expected_harness
        && entry.provider_instance_id.as_deref() == expected_instance
        && savings_match)
}

pub(super) async fn resolve_policy_cache_savings(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    reservation: &AiBudgetReservationRecord,
    cached_input_tokens: u64,
) -> Result<Option<i64>, OrmPublicError> {
    let rows = tx
        .query::<AiPricingPolicyRecord>()
        .filter(AiPricingPolicyRecordWhereInput {
            version_reference: Some(StringFilter {
                eq: Some(reservation.pricing_policy_version.clone()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let [policy] = rows.as_slice() else {
        return Ok(None);
    };
    let reservation_scope = AiScope {
        kind: reservation.scope_kind.clone(),
        id: reservation.scope_id.clone(),
        tenant_id: reservation.tenant_id.clone(),
    };
    if crate::orm_support::pricing_scope(policy) != reservation_scope
        || policy.provider_kind != reservation.provider_kind
        || policy.provider_model != reservation.provider_model
    {
        return Ok(None);
    }
    // Cache savings is optional derived metadata; degrade to `None` on any
    // validation or arithmetic error so it never aborts an authoritative
    // budget commit or background recovery transaction.
    let Ok(savings) =
        crate::orm_pricing::compute_cache_savings_microunits(policy, cached_input_tokens)
    else {
        return Ok(None);
    };
    Ok(i64::try_from(savings).ok())
}
