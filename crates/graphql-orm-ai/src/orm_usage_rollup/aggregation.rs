use std::collections::BTreeSet;

use uuid::Uuid;

use crate::usage_rollup::ComputedTimeBucket;
use crate::{AiError, AiUsageRecordSource, AiUsageRollupTotalsView};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum SessionKey {
    Orm(Uuid),
    External {
        harness_kind: String,
        provider_instance_id: String,
        external_session_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct RollupGroupKey {
    pub(super) time_bucket: Option<ComputedTimeBucket>,
    pub(super) source: Option<AiUsageRecordSource>,
    pub(super) provider_kind: Option<String>,
    pub(super) harness_kind: Option<String>,
    pub(super) provider_instance_id: Option<String>,
    pub(super) provider_model: Option<String>,
    pub(super) principal_kind: Option<String>,
    pub(super) principal_subject: Option<String>,
}

#[derive(Default)]
pub(super) struct BucketAccumulator {
    pub(super) totals: AiUsageRollupTotalsView,
    pub(super) sessions: BTreeSet<SessionKey>,
}

pub(super) struct NormalizedUsageRow {
    pub(super) source: AiUsageRecordSource,
    pub(super) timestamp: i64,
    pub(super) provider_kind: String,
    pub(super) harness_kind: Option<String>,
    pub(super) provider_instance_id: Option<String>,
    pub(super) provider_model: String,
    pub(super) principal_kind: String,
    pub(super) principal_subject: String,
    pub(super) session_key: Option<SessionKey>,
    pub(super) uncached_input_tokens: i64,
    pub(super) cached_input_tokens: i64,
    pub(super) cache_write_input_tokens: i64,
    pub(super) output_tokens: i64,
    pub(super) reasoning_output_tokens: i64,
    pub(super) total_tokens: i64,
    pub(super) tool_units: i64,
    pub(super) image_units: i64,
    pub(super) cost_microunits: Option<i64>,
    pub(super) cache_savings_microunits: Option<i64>,
}

pub(super) fn add_row_to_totals(
    totals: &mut AiUsageRollupTotalsView,
    row: &NormalizedUsageRow,
) -> Result<(), AiError> {
    let overflow =
        || AiError::InvalidConfiguration("AI usage rollup arithmetic overflow".to_owned());
    totals.uncached_input_tokens = totals
        .uncached_input_tokens
        .checked_add(row.uncached_input_tokens)
        .ok_or_else(overflow)?;
    totals.cached_input_tokens = totals
        .cached_input_tokens
        .checked_add(row.cached_input_tokens)
        .ok_or_else(overflow)?;
    totals.cache_write_input_tokens = totals
        .cache_write_input_tokens
        .checked_add(row.cache_write_input_tokens)
        .ok_or_else(overflow)?;
    totals.output_tokens = totals
        .output_tokens
        .checked_add(row.output_tokens)
        .ok_or_else(overflow)?;
    totals.reasoning_output_tokens = totals
        .reasoning_output_tokens
        .checked_add(row.reasoning_output_tokens)
        .ok_or_else(overflow)?;
    totals.total_tokens = totals
        .total_tokens
        .checked_add(row.total_tokens)
        .ok_or_else(overflow)?;
    totals.tool_units = totals
        .tool_units
        .checked_add(row.tool_units)
        .ok_or_else(overflow)?;
    totals.image_units = totals
        .image_units
        .checked_add(row.image_units)
        .ok_or_else(overflow)?;
    if let Some(cost) = row.cost_microunits {
        totals.cost_microunits = totals
            .cost_microunits
            .checked_add(cost)
            .ok_or_else(overflow)?;
    } else {
        totals.unpriced_record_count = totals
            .unpriced_record_count
            .checked_add(1)
            .ok_or_else(overflow)?;
    }
    if let Some(savings) = row.cache_savings_microunits {
        totals.cache_savings_microunits = totals
            .cache_savings_microunits
            .checked_add(savings)
            .ok_or_else(overflow)?;
    }
    totals.record_count = totals.record_count.checked_add(1).ok_or_else(overflow)?;
    Ok(())
}
