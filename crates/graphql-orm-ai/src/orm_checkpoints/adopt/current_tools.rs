//! Current-turn completed tool, step, protected payload, and egress verification.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::envelope::OpenedCheckpoint;
use crate::orm_checkpoints::payloads::CompletedToolCheckpointClass;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{canonical_json_hash, classification_value};
use crate::orm_support::map_orm;
use crate::persistence::{AiEgressEventRecord, AiRunStepRecord, AiToolCallRecord};
use crate::{AiError, AiRunLease, ContentProtectionContext, ModelInputBlock};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn verify_current_tools<'a>(
        &self,
        lease: &AiRunLease,
        class: CompletedToolCheckpointClass,
        opened: &'a OpenedCheckpoint,
        durable_ids: &mut BTreeSet<Uuid>,
        provider_call_ids: &mut BTreeSet<&'a str>,
    ) -> Result<(), AiError> {
        let expected_turn_index = i64::from(
            opened
                .provider_turns
                .checked_sub(1)
                .ok_or(AiError::Conflict)?,
        );
        let provider_response_id = opened.provider_response_id.as_deref();
        let current_stateless_evidence = opened
            .stateless_evidence
            .as_ref()
            .map(|evidence| &evidence.tools[evidence.tools.len() - evidence.current_tool_count..]);
        for (index, (((tool, provider_tool), input), transfer)) in opened
            .completed_tools
            .iter()
            .zip(&opened.provider_tool_calls)
            .zip(opened.continuation.input())
            .zip(opened.continuation.transfers())
            .enumerate()
        {
            if !durable_ids.insert(tool.id)
                || !provider_call_ids.insert(tool.provider_call_id.as_str())
                || tool.provider_call_id != provider_tool.call_id
                || tool.model_input != *input
                || tool.egress_manifest != *transfer
            {
                return Err(AiError::Conflict);
            }
            let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = input
            else {
                return Err(AiError::Conflict);
            };
            if current_stateless_evidence.is_some_and(|evidence| {
                evidence.get(index).is_none_or(|item| {
                    item.call_id != provider_tool.call_id
                        || item.tool_id != provider_tool.tool_id
                        || provider_tool.provider_name.as_deref()
                            != Some(item.provider_name.as_str())
                        || item.tool_fingerprint != provider_tool.tool_fingerprint
                        || item.arguments != provider_tool.arguments
                        || item.output != *output
                })
            }) || call_id != &provider_tool.call_id
                || tool_id != &provider_tool.tool_id
                || !opened.route.matches_manifest(
                    transfer,
                    lease,
                    &opened.scope,
                    &opened.provider_kind,
                    &opened.provider_model,
                )
                || transfer.sources.len() != 1
                || transfer.sources[0].kind != "application_tool_result"
                || crate::tool_media::source_call_hint(&transfer.sources[0].reference)
                    != Some(tool.id)
            {
                return Err(AiError::EgressDenied);
            }
            let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool.id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            if transfer.sources[0].reference
                != self
                    .expected_application_source(lease, &opened.scope, &call, output)
                    .await?
            {
                return Err(AiError::EgressDenied);
            }
            let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool.id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            let manifest_hash = transfer.stable_hash();
            let classification = classification_value(transfer.maximum_classification());
            if call.run_id != lease.run_id().0
                || call.lease_generation != opened.lease_generation
                || call.provider_call_id != provider_tool.call_id
                || call.provider_kind.as_deref() != Some(opened.provider_kind.as_str())
                || call.provider_model.as_deref() != Some(opened.provider_model.as_str())
                || call.provider_response_id.as_deref() != provider_response_id
                || call.budget_reservation_id != Some(opened.budget_reservation_id)
                || call.provider_turn_index != expected_turn_index
                || usize::try_from(call.tool_call_index).ok() != Some(index)
                || call.tool_id != provider_tool.tool_id
                || call.tool_fingerprint != provider_tool.tool_fingerprint
                || call.argument_hash != canonical_json_hash(&provider_tool.arguments)?
                || call.risk != class.durable_risk()
                || call.approval_id.is_some()
                || call.state != tool.state
                || !matches!(call.state.as_str(), "completed" | "execution_failed")
                || call.result_egress_manifest_hash.as_deref() != Some(manifest_hash.as_str())
                || call.result_egress_decision_id.is_none()
                || call.authorization_code.is_none()
                || call.disclosure_schema_fingerprint.is_none()
                || call.result_classification.as_deref() != Some(classification)
                || (call.state == "completed"
                    && (call.authorization_policy_version.is_none()
                        || call.authorization_state_digest.is_none()))
                || call.completed_at.is_none()
                || call.correlation_id.as_deref() != Some(opened.correlation_id.as_str())
                || step.run_id != lease.run_id().0
                || step.lease_generation != opened.lease_generation
                || step.state != call.state
                || step.finished_at.is_none()
            {
                return Err(AiError::Conflict);
            }
            let arguments = self
                .open(
                    &opened.policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool.id.to_string(),
                        field: "protected_arguments".to_owned(),
                        scope: opened.scope.clone(),
                    },
                    call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            let result = self
                .open(
                    &opened.policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool.id.to_string(),
                        field: "protected_result".to_owned(),
                        scope: opened.scope.clone(),
                    },
                    call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            if arguments != provider_tool.arguments || result != *output {
                return Err(AiError::Conflict);
            }
            let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
            let event =
                AiEgressEventRecord::find_by_id(self.run_service.custody_database(), &decision_id)
                    .await
                    .map_err(|error| map_orm(OrmPublicError::from(error)))?
                    .ok_or(AiError::NotFound)?;
            if event.run_id != Some(lease.run_id().0)
                || event.principal_subject != lease.principal_reference().subject
                || event.scope_kind != opened.scope.kind
                || event.scope_id != opened.scope.id
                || event.manifest_hash != manifest_hash
                || event.destination != transfer.destination
                || event.capability != "tool_result"
                || event.classification != classification
                || event.outcome != "allow"
                || u64::try_from(event.estimated_bytes).ok() != Some(transfer.estimated_bytes)
                || u64::try_from(event.estimated_tokens).ok() != Some(transfer.estimated_tokens)
            {
                return Err(AiError::EgressDenied);
            }
        }
        Ok(())
    }
}
