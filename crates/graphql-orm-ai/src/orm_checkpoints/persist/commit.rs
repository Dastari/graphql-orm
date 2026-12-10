//! Checkpoint payload assembly, content protection, hash calculation, and
//! fenced append orchestration for general checkpoint persistence.

use serde_json::json;
use uuid::Uuid;

use super::validation::PersistCheckpointRequest;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::enforce_size;
use crate::orm_runs::{PreparedCoordinatorCheckpoint, coordinator_checkpoint_hash};
use crate::{AiAgentContinuation, AiError, AiRunLease, ContentProtectionContext};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn persist(
        &self,
        request: PersistCheckpointRequest<'_>,
    ) -> Result<AiRunLease, AiError> {
        let validated = self.validate_persist_request(&request).await?;
        let authority = self
            .verify_persist_authority(&request, validated.completed_class)
            .await?;
        let checkpoint_id = Uuid::new_v4();
        let evidence = self
            .validate_completed_tool_evidence(&request, validated.completed_class)
            .await?;

        let mut payload = json!({
            "formatVersion": 2,
            "checkpointKind": request.checkpoint_kind,
            "providerTurns": request.provider_turns,
            "totalToolCalls": request.total_tool_calls,
            "scope": request.scope,
            "ruleFingerprint": request.rules.fingerprint(),
            "ruleUsage": request.rule_usage,
            "correlationId": request.correlation_id,
            "resultEgressRoute": request.route.checkpoint_value(),
            "providerResult": request.result.checkpoint_value(),
            "completedTools": evidence.protected_tool_values,
            "continuation": request.continuation.map(AiAgentContinuation::checkpoint_value),
        });
        if let Some(proof) = &validated.completed_native {
            // Separate kind and ordered evidence are never adopted as pending calls.
            payload["nativeCompletedOutcomes"] = json!(proof.outcomes);
        }
        enforce_size(&payload, self.limits.maximum_state_bytes)?;
        let protected_state = self
            .protect(
                &authority.policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: request.scope.clone(),
                },
                payload,
            )
            .await?;
        enforce_size(&protected_state, self.limits.maximum_state_bytes)?;

        self.reverify_persist_authority(&request, validated.completed_class, &authority)
            .await?;
        let checkpoint_hash = coordinator_checkpoint_hash(
            request.lease.run_id(),
            request.lease.attempt_id(),
            request.lease.lease_generation(),
            checkpoint_id,
            request.checkpoint_kind,
            request.result.provider_kind().as_str(),
            request.result.provider_model(),
            request.result.provider_response_id(),
            request.result.budget_reservation_id().0,
            &protected_state,
        )?;
        self.run_service
            .append_coordinator_checkpoint(
                request.lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: validated.completed_native.map(|proof| {
                        crate::orm_runs::PreparedNativeCheckpointBinding::Completed {
                            tool_versions: proof.tool_versions,
                        }
                    }),
                    id: checkpoint_id,
                    checkpoint_kind: request.checkpoint_kind.to_owned(),
                    provider_kind: request.result.provider_kind().as_str().to_owned(),
                    provider_model: request.result.provider_model().to_owned(),
                    provider_response_id: request.result.provider_response_id().map(str::to_owned),
                    retained_response_profile: request.result.retained_response_profile(),
                    budget_reservation_id: request.result.budget_reservation_id().0,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: evidence.prepared_tools,
                },
            )
            .await
    }
}
