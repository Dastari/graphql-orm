//! Checkpoint payload serialization and native interactive tool-outcome validation.

use std::collections::BTreeSet;

use super::AiProviderCallResult;
use crate::{AiError, ModelInputBlock};

impl AiProviderCallResult {
    pub(crate) fn checkpoint_value(&self) -> serde_json::Value {
        serde_json::json!({
            "formatVersion": 2,
            "sessionId": self.session_id.0,
            "runId": self.run_id.0,
            "attemptId": self.attempt_id,
            "leaseGeneration": self.lease_generation,
            "providerKind": self.provider_kind,
            "providerModel": self.provider_model,
            "reasoningEffort": self.request_snapshot.reasoning_effort,
            "events": self.events,
            "usage": self.usage,
            "cachedInputTokens": self.cached_input_tokens,
            "builtinUsage": self.builtin_usage,
            "providerResponseId": self.provider_response_id,
            "budgetReservationId": self.budget_reservation_id.0,
            "previousResponseId": self.previous_response_id,
            "toolCalls": self.tool_calls.iter().map(|call| serde_json::json!({
                "callId": call.call_id,
                "toolId": call.tool_id.as_str(),
                "providerName": call.provider_name,
                "toolFingerprint": call.tool_fingerprint,
                "arguments": call.arguments,
            })).collect::<Vec<_>>(),
        })
    }

    pub(crate) fn native_outcome_checkpoint_values(
        &self,
    ) -> Result<Vec<serde_json::Value>, AiError> {
        if self.tool_calls.len()
            != self.interactive_tool_results.len() + self.native_control_receipts.len()
        {
            return Err(AiError::Conflict);
        }
        let mut seen = BTreeSet::new();
        self.tool_calls.iter().enumerate().map(|(index, call)| {
            if !seen.insert(call.call_id()) { return Err(AiError::Conflict); }
            let applications = self.interactive_tool_results.iter().filter(|result| result.provider_call_id() == call.call_id()).collect::<Vec<_>>();
            let controls = self.native_control_receipts.iter().filter(|receipt| receipt.provider_call_id() == call.call_id()).collect::<Vec<_>>();
            let (id, input, manifest, kind, control_kind) = match (applications.as_slice(), controls.as_slice()) {
                ([result], []) => (result.id(), result.model_input().ok_or(AiError::EgressDenied)?, result.egress_manifest().ok_or(AiError::EgressDenied)?, "Application", None),
                ([], [receipt]) => (receipt.tool_call_id(), receipt.model_input(), receipt.egress_manifest(), "FrameworkControl", Some(receipt.kind())),
                _ => return Err(AiError::Conflict),
            };
            if !matches!(input, ModelInputBlock::ToolResult {call_id, tool_id, ..} if call_id == call.call_id() && tool_id == call.tool_id().as_str()) || manifest.capability != crate::AiEgressCapability::ToolResult {
                return Err(AiError::Conflict);
            }
            Ok(serde_json::json!({"formatVersion":1,"kind":kind,"callIndex":index,"providerCallId":call.call_id(),"toolCallId":id.0,"modelInput":input,"egressManifest":manifest,"controlKind":control_kind}))
        }).collect()
    }

    pub(crate) fn completes_interactive_tool_calls(&self) -> bool {
        self.native_outcome_checkpoint_values().is_ok()
    }
}
