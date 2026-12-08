//! Parked-wait confirmation and recovery reconciliation against persisted wait graphs.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};
use time::OffsetDateTime;

use super::super::audit::append_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::record_scope_from_binding;
use super::validation::{
    persisted_wait_identity, validate_native_wait_source, validate_parked_proof,
    validate_wait_confirmation,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::canonical_second;
use crate::orm_support::{map_orm, map_transaction};
use crate::persistence::{
    AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput, AiRunRecord, AiSessionRecord,
};
use crate::{AiError, AiProviderSessionParkedWait, AiProviderSessionState};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn confirm_parked_wait_inner(
        &self,
        parked: &AiProviderSessionParkedWait,
    ) -> Result<(), AiError> {
        let observed =
            AiProviderSessionBindingRecord::find_by_id(&self.database, &parked.binding_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let principal_reference: PrincipalReference =
            serde_json::from_value(observed.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let current = self.resolve_current(&principal_reference).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &observed.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let scope = self
            .authorize_session(current.principal(), &session)
            .await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let parked = parked.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&parked.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_parked_proof(&binding, &parked)?;
                    let durable_session = tx
                        .find_by_id::<AiSessionRecord>(&binding.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if durable_session != session
                        || record_scope_from_binding(&binding) != scope
                        || binding.owner_principal_kind != durable_session.owner_principal_kind
                        || binding.owner_subject != durable_session.owner_subject
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let run = tx
                        .find_by_id::<AiRunRecord>(&parked.source_run_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let source_checkpoint = tx
                        .query::<AiRunCheckpointRecord>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(parked.source_checkpoint_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_native_wait_source(tx, &source_checkpoint, parked.wait, true).await?;
                    if source_checkpoint.run_id != run.id
                        || source_checkpoint.attempt_id != parked.source_attempt_id
                        || source_checkpoint.lease_generation != parked.source_run_lease_generation
                        || !matches!(
                            source_checkpoint.checkpoint_kind.as_str(),
                            "provider_turn_persisted" | "native_approval_provider_turn_persisted"
                        )
                        || source_checkpoint.checkpoint_hash != parked.source_checkpoint_fingerprint
                        || run.lease_owner.is_some()
                        || run.lease_expires_at.is_some()
                        || run.lease_heartbeat_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let parked_checkpoint_id = run
                        .latest_checkpoint_id
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let parked_checkpoint = tx
                        .query::<AiRunCheckpointRecord>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(parked_checkpoint_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let wait_expires_at = validate_wait_confirmation(
                        tx,
                        &binding,
                        &run,
                        &source_checkpoint,
                        &parked_checkpoint,
                        parked.wait,
                        now,
                    )
                    .await?;
                    if binding.parked_confirmed_at.is_some() {
                        if binding.parked_checkpoint_id != Some(parked_checkpoint.id)
                            || binding.parked_checkpoint_fingerprint.as_deref()
                                != Some(parked_checkpoint.checkpoint_hash.as_str())
                            || binding.parked_expires_at != Some(wait_expires_at)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        return Ok(());
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(
                                        AiProviderSessionState::ParkedWait.as_str().to_owned(),
                                    ),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderSessionBindingRecordInput {
                                parked_checkpoint_id: Some(Some(parked_checkpoint.id)),
                                parked_checkpoint_fingerprint: Some(Some(
                                    parked_checkpoint.checkpoint_hash,
                                )),
                                parked_confirmed_at: Some(Some(now.unix_timestamp())),
                                parked_expires_at: Some(Some(wait_expires_at)),
                                claim_owner: Some(None),
                                claim_expires_at: Some(None),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_audit(
                        tx,
                        "ai.provider_session.wait_confirmed",
                        binding.id,
                        "provider_session_wait_graph_confirmed",
                        run.id,
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }
}

pub(in crate::orm_provider_session) async fn reconcile_parked_confirmation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    binding: &AiProviderSessionBindingRecord,
    now: OffsetDateTime,
) -> Result<bool, OrmPublicError> {
    let Some(run_id) = binding.claimed_run_id else {
        return Ok(false);
    };
    let Some(source_checkpoint_id) = binding.parked_source_checkpoint_id else {
        return Ok(false);
    };
    let Some(run) = tx
        .find_by_id::<AiRunRecord>(&run_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(false);
    };
    let Some(parked_checkpoint_id) = run.latest_checkpoint_id else {
        return Ok(false);
    };
    let source_checkpoint = tx
        .query::<AiRunCheckpointRecord>()
        .filter(AiRunCheckpointRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(source_checkpoint_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?;
    let parked_checkpoint = tx
        .query::<AiRunCheckpointRecord>()
        .filter(AiRunCheckpointRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(parked_checkpoint_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?;
    let (Some(source_checkpoint), Some(parked_checkpoint)) = (source_checkpoint, parked_checkpoint)
    else {
        return Ok(false);
    };
    let wait = persisted_wait_identity(binding)?;
    let Ok(wait_expires_at) = validate_wait_confirmation(
        tx,
        binding,
        &run,
        &source_checkpoint,
        &parked_checkpoint,
        wait,
        now,
    )
    .await
    else {
        return Ok(false);
    };
    let outcome = tx
        .compare_and_swap::<AiProviderSessionBindingRecord>(
            &binding.id,
            binding.row_version,
            AiProviderSessionBindingRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(AiProviderSessionState::ParkedWait.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                parked_checkpoint_id: Some(Some(parked_checkpoint.id)),
                parked_checkpoint_fingerprint: Some(Some(parked_checkpoint.checkpoint_hash)),
                parked_confirmed_at: Some(Some(now.unix_timestamp())),
                parked_expires_at: Some(Some(wait_expires_at)),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    Ok(matches!(outcome, ConditionalUpdateOutcome::Updated(_)))
}
