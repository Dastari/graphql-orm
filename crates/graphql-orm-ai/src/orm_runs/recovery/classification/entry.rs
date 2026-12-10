//! Entrypoint and checkpoint-kind dispatch for expired-lease classification.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;

use super::super::super::fencing::persisted_state;
use super::super::super::native_checkpoints;
use super::super::super::types::{AiRunLease, AiRunServiceLimits};
use super::super::filtering::{missing_linked_row, recovery_state_invalid};
use super::assistant_output::validate_assistant_output_checkpoint;
use super::tool_batch::validate_tool_batch_checkpoint;
use super::transition::{
    CheckpointClassification, ExpiredLeaseTransition, select_expired_lease_transition,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput, AiRunRecord};

/// Classifies one expired lease from committed rows only. Every write happens
/// in [`recover_expired_run`]; malformed linked state returns `InternalError`.
pub(in crate::orm_runs::recovery) async fn classify_expired_lease(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    lease: &AiRunLease,
    now: OffsetDateTime,
    limits: AiRunServiceLimits,
    filtering_excluded: bool,
) -> Result<ExpiredLeaseTransition, OrmPublicError> {
    // A missing linked row, or a check that needs a complete set of rows, is
    // proof of a stored defect only when no read can have been filtered
    // (see [`recovery_filtering_excluded`]). Field-to-field contradictions
    // between rows that were read are durable regardless.
    let current_state = persisted_state(current)?;
    let checkpoint_classification = if let Some(checkpoint_id) = current.latest_checkpoint_id {
        let checkpoint = tx
            .query::<AiRunCheckpointRecord>()
            .filter(AiRunCheckpointRecordWhereInput {
                id: Some(UuidFilter {
                    eq: Some(checkpoint_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(1)
            .fetch_one()
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(|| missing_linked_row(filtering_excluded))?;
        // A checkpoint written by an earlier attempt is inherited only by an
        // adoption requeue: `claim_once` keeps the pointer for the adopting
        // attempt, which clears it when it consumes the batch. Validate it
        // against the attempt and generation that wrote it.
        let source_attempt_id = checkpoint.attempt_id;
        let source_generation = checkpoint.lease_generation;
        let inherited = source_generation < lease.lease_generation;
        if checkpoint.run_id != current.id
            || source_generation > lease.lease_generation
            || (!inherited && source_attempt_id != lease.attempt_id)
            || (inherited
                && !matches!(
                    checkpoint.checkpoint_kind.as_str(),
                    "tool_batch_persisted"
                        | "supervised_tool_batch_persisted"
                        | native_checkpoints::OUTCOME_KIND
                ))
        {
            return Err(recovery_state_invalid());
        }
        if checkpoint.checkpoint_kind == "assistant_output_persisted" {
            let provider_response_id = validate_assistant_output_checkpoint(
                tx,
                current,
                lease,
                checkpoint,
                filtering_excluded,
            )
            .await?;
            CheckpointClassification {
                final_checkpoint: Some(provider_response_id),
                adoptable_tool_batch: false,
                inherited_checkpoint: inherited,
            }
        } else if matches!(
            checkpoint.checkpoint_kind.as_str(),
            "tool_batch_persisted"
                | "supervised_tool_batch_persisted"
                | native_checkpoints::OUTCOME_KIND
        ) {
            validate_tool_batch_checkpoint(tx, current, lease, &checkpoint, filtering_excluded)
                .await?;
            CheckpointClassification {
                final_checkpoint: None,
                adoptable_tool_batch: true,
                inherited_checkpoint: inherited,
            }
        } else {
            CheckpointClassification {
                final_checkpoint: None,
                adoptable_tool_batch: false,
                inherited_checkpoint: inherited,
            }
        }
    } else {
        CheckpointClassification {
            final_checkpoint: None,
            adoptable_tool_batch: false,
            inherited_checkpoint: false,
        }
    };
    select_expired_lease_transition(
        current,
        current_state,
        now,
        limits,
        checkpoint_classification,
    )
}
