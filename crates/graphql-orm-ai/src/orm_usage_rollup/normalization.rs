use super::aggregation::{NormalizedUsageRow, SessionKey};
use super::validation::{validate_external_channels, validate_orm_channels};
use crate::persistence::{AiExternalUsageEntryRecord, AiUsageEntryRecord};
use crate::{AiError, AiUsageDetailView, AiUsageRecordSource};

pub(super) fn normalize_orm_row(record: AiUsageEntryRecord) -> Result<NormalizedUsageRow, AiError> {
    let (uncached_input_tokens, output_tokens, total_tokens) = validate_orm_channels(&record)?;
    Ok(NormalizedUsageRow {
        source: AiUsageRecordSource::Orm,
        timestamp: record.created_at,
        provider_kind: record.provider_kind,
        harness_kind: record.harness_kind,
        provider_instance_id: record.provider_instance_id,
        provider_model: record.provider_model,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_key: record.session_id.map(SessionKey::Orm),
        uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: record.tool_units,
        image_units: record.image_units,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
    })
}

pub(super) fn normalize_external_row(
    record: AiExternalUsageEntryRecord,
) -> Result<NormalizedUsageRow, AiError> {
    let total_tokens = validate_external_channels(&record)?;
    let session_key =
        (!record.external_session_id.trim().is_empty()).then(|| SessionKey::External {
            harness_kind: record.harness_kind.clone(),
            provider_instance_id: record.provider_instance_id.clone(),
            external_session_id: record.external_session_id.clone(),
        });
    Ok(NormalizedUsageRow {
        source: AiUsageRecordSource::External,
        timestamp: record.recorded_at,
        provider_kind: record.provider_kind,
        harness_kind: Some(record.harness_kind),
        provider_instance_id: Some(record.provider_instance_id),
        provider_model: record.provider_model,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_key,
        uncached_input_tokens: record.uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens: record.output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: 0,
        image_units: 0,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
    })
}

pub(super) fn detail_view_from_orm(
    record: AiUsageEntryRecord,
) -> Result<AiUsageDetailView, AiError> {
    let (uncached_input_tokens, output_tokens, total_tokens) = validate_orm_channels(&record)?;
    Ok(AiUsageDetailView {
        id: record.id,
        source: AiUsageRecordSource::Orm,
        budget_reservation_id: Some(record.budget_reservation_id),
        dedupe_key: None,
        scope_kind: record.scope_kind,
        scope_id: record.scope_id,
        tenant_id: record.tenant_id,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_id: record.session_id,
        external_session_id: None,
        run_id: record.run_id,
        provider_kind: record.provider_kind,
        harness_kind: record.harness_kind,
        provider_instance_id: record.provider_instance_id,
        provider_model: record.provider_model,
        uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: record.tool_units,
        image_units: record.image_units,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
        created_at: record.created_at,
    })
}

pub(super) fn detail_view_from_external(
    record: AiExternalUsageEntryRecord,
) -> Result<AiUsageDetailView, AiError> {
    let total_tokens = validate_external_channels(&record)?;
    Ok(AiUsageDetailView {
        id: record.id,
        source: AiUsageRecordSource::External,
        budget_reservation_id: None,
        dedupe_key: Some(record.dedupe_key),
        scope_kind: record.scope_kind,
        scope_id: record.scope_id,
        tenant_id: record.tenant_id,
        principal_kind: record.principal_kind,
        principal_subject: record.principal_subject,
        session_id: None,
        external_session_id: Some(record.external_session_id),
        run_id: None,
        provider_kind: record.provider_kind,
        harness_kind: Some(record.harness_kind),
        provider_instance_id: Some(record.provider_instance_id),
        provider_model: record.provider_model,
        uncached_input_tokens: record.uncached_input_tokens,
        cached_input_tokens: record.cached_input_tokens,
        cache_write_input_tokens: record.cache_write_input_tokens,
        output_tokens: record.output_tokens,
        reasoning_output_tokens: record.reasoning_output_tokens,
        total_tokens,
        tool_units: 0,
        image_units: 0,
        cost_microunits: record.cost_microunits,
        cache_savings_microunits: record.cache_savings_microunits,
        created_at: record.recorded_at,
    })
}
