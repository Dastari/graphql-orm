//! Completed tool-result egress, record linkage, and continuation replay
//! transfer validation for general checkpoint persistence.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;

use super::validation::PersistCheckpointRequest;
use crate::AiError;
use crate::orm_checkpoints::payloads::CompletedToolCheckpointClass;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_runs::PreparedCoordinatorCheckpointTool;
use crate::orm_support::map_orm;
use crate::persistence::AiToolCallRecord;

pub(super) struct ValidatedToolEvidence {
    pub(super) protected_tool_values: Vec<serde_json::Value>,
    pub(super) prepared_tools: Vec<PreparedCoordinatorCheckpointTool>,
}

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_completed_tool_evidence(
        &self,
        request: &PersistCheckpointRequest<'_>,
        completed_class: Option<CompletedToolCheckpointClass>,
    ) -> Result<ValidatedToolEvidence, AiError> {
        let mut protected_tool_values = Vec::with_capacity(request.completed_tools.len());
        let mut prepared_tools = Vec::with_capacity(request.completed_tools.len());
        let mut unique_ids = BTreeSet::new();
        let mut unique_provider_calls = BTreeSet::new();
        let mut unique_manifest_hashes = BTreeSet::new();
        for (expected, persisted) in request
            .result
            .tool_calls()
            .iter()
            .zip(request.completed_tools)
        {
            let manifest = persisted
                .egress_manifest()
                .filter(|manifest| {
                    request.route.matches_manifest(
                        manifest,
                        request.lease,
                        request.scope,
                        request.result.provider_kind().as_str(),
                        request.result.provider_model(),
                    ) && manifest.sources.len() == 1
                        && manifest.sources[0].kind == "application_tool_result"
                        && crate::tool_media::source_call_hint(&manifest.sources[0].reference)
                            == Some(persisted.id().0)
                })
                .ok_or(AiError::EgressDenied)?;
            if persisted.provider_call_id() != expected.call_id()
                || persisted.model_input().is_none_or(|input| {
                    !matches!(input, crate::ModelInputBlock::ToolResult {
                        call_id,
                        tool_id,
                        ..
                    } if call_id == expected.call_id() && tool_id == expected.tool_id().as_str())
                })
                || !unique_ids.insert(persisted.id())
                || !unique_provider_calls.insert(persisted.provider_call_id())
                || !unique_manifest_hashes.insert(manifest.stable_hash())
            {
                return Err(AiError::Conflict);
            }
            if let Some(class) = completed_class {
                let call = AiToolCallRecord::find_by_id(
                    self.run_service.custody_database(),
                    &persisted.id().0,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                if call.run_id != request.lease.run_id().0
                    || call.lease_generation != request.lease.lease_generation()
                    || call.provider_call_id != expected.call_id()
                    || call.tool_id != expected.tool_id().as_str()
                    || call.tool_fingerprint != expected.tool_fingerprint()
                    || call.risk != class.durable_risk()
                    || call.approval_id.is_some()
                    || !matches!(call.state.as_str(), "completed" | "execution_failed")
                    || call.completed_at.is_none()
                {
                    return Err(AiError::Conflict);
                }
            }
            protected_tool_values.push(persisted.checkpoint_value().ok_or(AiError::EgressDenied)?);
            prepared_tools.push(PreparedCoordinatorCheckpointTool {
                id: persisted.id().0,
                provider_call_id: expected.call_id().to_owned(),
                tool_id: expected.tool_id().as_str().to_owned(),
                result_egress_manifest_hash: manifest.stable_hash(),
            });
        }
        if let Some(continuation) = request.continuation {
            for transfer in continuation.replay_transfers() {
                if !request.route.matches_manifest(
                    transfer,
                    request.lease,
                    request.scope,
                    request.result.provider_kind().as_str(),
                    request.result.provider_model(),
                ) || transfer.sources.len() != 1
                    || transfer.sources[0].kind != "application_tool_result"
                    || crate::tool_media::source_call_hint(&transfer.sources[0].reference).is_none()
                    || !unique_manifest_hashes.insert(transfer.stable_hash())
                {
                    return Err(AiError::EgressDenied);
                }
            }
        }
        Ok(ValidatedToolEvidence {
            protected_tool_values,
            prepared_tools,
        })
    }
}
