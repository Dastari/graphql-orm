//! Truthful replay of subscription results withheld from the provider.

use crate::{
    AiEgressCapability, AiEgressManifest, AiProviderCallPlan, ModelContinuation,
    ModelConversationMessage, ModelInputBlock,
};

/// Why a planned provider turn cannot be dispatched after a durable-wait
/// admission ([`AiProviderCallPlan::withhold_subscription_results`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiSubscriptionAdmissionFailure {
    /// The turn would deliver a refused result now.
    Refused(crate::AiSubscriptionResultRefusal),
    /// Admission or the marker's exact replay and egress binding could not
    /// be proved.
    Unapplied,
}

impl AiSubscriptionAdmissionFailure {
    /// The durable code a refused turn records.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Refused(refusal) => refusal.code(),
            Self::Unapplied => "subscription_result_admission_failed",
        }
    }
}

const WITHHELD_REPLAY_SOURCE: &str = "withheld_subscription_result";

#[derive(Clone, Copy)]
pub(crate) enum ReplayToolSource {
    Application(uuid::Uuid),
    Subscription(uuid::Uuid),
}

/// The durable origin of a replay transfer and, for a withheld marker, the
/// original manifest hash. A marker does not retain the payload's source.
pub(crate) fn replay_tool_source(
    manifest: &AiEgressManifest,
) -> Option<(ReplayToolSource, Option<&str>)> {
    let [source] = manifest.sources.as_slice() else {
        return None;
    };
    match source.kind.as_str() {
        WITHHELD_REPLAY_SOURCE => {
            let (family, reference) = source.reference.split_once(':')?;
            let (id, hash) = reference.split_once(':')?;
            let id = crate::tool_media::source_call_hint(id)?;
            if !crate::valid_sha256(hash)
                || source.classification != crate::DataClassification::Public
                || source.trust != crate::AiSourceTrust::TrustedRuntime
                || manifest.estimated_tokens != 0
                || manifest.attachment_count != 0
            {
                return None;
            }
            let origin = match family {
                "application" => ReplayToolSource::Application(id),
                "subscription" => ReplayToolSource::Subscription(id),
                _ => return None,
            };
            Some((origin, Some(hash)))
        }
        "application_tool_result" => Some((
            ReplayToolSource::Application(crate::tool_media::source_call_hint(&source.reference)?),
            None,
        )),
        "application_subscription_event" | "subscription_wait_outcome" => {
            let (id, suffix) = source.reference.strip_prefix("v1:")?.split_once(':')?;
            let valid = match source.kind.as_str() {
                "application_subscription_event" => {
                    source.trust == crate::AiSourceTrust::ResolverResult
                        && crate::valid_sha256(suffix)
                }
                _ => {
                    source.trust == crate::AiSourceTrust::TrustedRuntime
                        && matches!(suffix, "timeout" | "event_limit")
                }
            };
            if !valid {
                return None;
            }
            Some((
                ReplayToolSource::Subscription(crate::tool_media::source_call_hint(id)?),
                None,
            ))
        }
        _ => None,
    }
}

/// The fixed model-facing substitute for a withheld replay result. Choose the
/// largest marker that fits within the original serialized output's size.
pub(crate) fn withheld_subscription_output(
    refusal: crate::AiSubscriptionResultRefusal,
    maximum_bytes: usize,
) -> Option<serde_json::Value> {
    [
        serde_json::json!({
            "historicalToolContentWithheld": true,
            "executionRepeated": false,
            "reason": refusal.code(),
        }),
        serde_json::json!({"historicalToolContentWithheld": true}),
        serde_json::json!({}),
    ]
    .into_iter()
    .find(|marker| marker.to_string().len() <= maximum_bytes)
}

pub(crate) fn valid_withheld_replay_output(
    manifest: &AiEgressManifest,
    call_id: &str,
    tool_id: &str,
    output: &serde_json::Value,
) -> bool {
    let bytes = output.to_string().len();
    manifest.estimated_bytes == crate::provider::tool_result_egress_bytes(call_id, tool_id, output)
        && [
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
            crate::AiSubscriptionResultRefusal::CapabilityStale,
        ]
        .into_iter()
        .any(|refusal| withheld_subscription_output(refusal, bytes).as_ref() == Some(output))
}

pub(crate) fn withheld_replay_manifest(
    original: &AiEgressManifest,
    call_id: &str,
    tool_id: &str,
    marker: &serde_json::Value,
) -> Option<AiEgressManifest> {
    let (origin, None) = replay_tool_source(original)? else {
        return None;
    };
    let (family, id) = match origin {
        ReplayToolSource::Application(id) => ("application", id),
        ReplayToolSource::Subscription(id) => ("subscription", id),
    };
    let mut withheld = original.clone();
    withheld.sources = vec![crate::AiDataSourceRef {
        kind: WITHHELD_REPLAY_SOURCE.to_owned(),
        reference: format!("{family}:{id}:{}", original.stable_hash()),
        classification: crate::DataClassification::Public,
        trust: crate::AiSourceTrust::TrustedRuntime,
    }];
    withheld.estimated_bytes = crate::provider::tool_result_egress_bytes(call_id, tool_id, marker);
    withheld.estimated_tokens = 0;
    withheld.attachment_count = 0;
    Some(withheld)
}

impl AiProviderCallPlan {
    /// Applies a final durable-wait admission
    /// ([`crate::AiAgentCheckpointAdopter::admit_subscription_results`]) to
    /// this planned turn. Hosts that drive provider turns themselves call it
    /// immediately before [`AiProviderCallExecutor::execute`](crate::AiProviderCallExecutor::execute).
    ///
    /// A refused result this turn would deliver now (a tool result in the
    /// request input) refuses the turn. A refused result in stateless replay
    /// history is replaced with a fixed marker. The result and inference
    /// manifests are updated for the replacement, within the original budget
    /// ceiling. Returns whether history changed. An
    /// [`crate::AiAgentLoopGuard`] must then be rebound to the new chain with
    /// [`crate::AiAgentLoopGuard::rebind_withheld_history`].
    ///
    /// # Errors
    ///
    /// Returns [`AiSubscriptionAdmissionFailure::Refused`] for a refused
    /// result delivered now and [`AiSubscriptionAdmissionFailure::Unapplied`]
    /// if the marker cannot be bound to the replay transfer and budget.
    pub fn withhold_subscription_results(
        &mut self,
        withheld: &[crate::AiWithheldSubscriptionResult],
    ) -> Result<bool, AiSubscriptionAdmissionFailure> {
        if withheld.is_empty() {
            return Ok(false);
        }
        let refusal_of = |call_id: &str| {
            withheld
                .iter()
                .find(|result| result.provider_call_id() == call_id)
                .map(crate::AiWithheldSubscriptionResult::refusal)
        };
        for input in &self.request.input {
            if let ModelInputBlock::ToolResult { call_id, .. } = input
                && let Some(refusal) = refusal_of(call_id)
            {
                return Err(AiSubscriptionAdmissionFailure::Refused(refusal));
            }
        }
        let Some(ModelContinuation::StatelessConversation { messages, .. }) =
            &self.request.continuation
        else {
            return Ok(false);
        };
        if !messages.iter().any(|message| {
            matches!(message, ModelConversationMessage::Tool { call_id, .. }
                if refusal_of(call_id).is_some())
        }) {
            return Ok(false);
        }

        // Continuations append transfers in message order, then append
        // transfers for the current input. Stage all changes together so a
        // failed binding cannot leave a partially rewritten plan.
        let failed = AiSubscriptionAdmissionFailure::Unapplied;
        let mut request = self.request.clone();
        let mut transfers = self.transfers.clone();
        let Some(ModelContinuation::StatelessConversation { messages, .. }) =
            &mut request.continuation
        else {
            return Err(failed);
        };
        let mut tool_transfers = transfers
            .iter_mut()
            .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult);
        let mut replaced_sources = Vec::new();
        for message in messages {
            let ModelConversationMessage::Tool {
                call_id,
                tool_id,
                output,
                ..
            } = message
            else {
                continue;
            };
            let transfer = tool_transfers.next().ok_or(failed)?;
            let Some(refusal) = refusal_of(call_id) else {
                continue;
            };
            if replay_tool_source(transfer).is_some_and(|(_, hash)| hash.is_some()) {
                if !valid_withheld_replay_output(transfer, call_id, tool_id, output) {
                    return Err(failed);
                }
                continue;
            }
            let marker =
                withheld_subscription_output(refusal, output.to_string().len()).ok_or(failed)?;
            let replacement =
                withheld_replay_manifest(transfer, call_id, tool_id, &marker).ok_or(failed)?;
            replaced_sources.push(transfer.sources[0].clone());
            *transfer = replacement;
            *output = marker;
        }
        if tool_transfers.count()
            != request
                .input
                .iter()
                .filter(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
                .count()
        {
            return Err(failed);
        }
        if replaced_sources.is_empty() {
            return Ok(false);
        }
        let bytes = request
            .conservative_provider_egress_bytes(&self.provider_kind)
            .map_err(|_| failed)?;
        let inference = transfers
            .iter_mut()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .ok_or(failed)?;
        if bytes
            > self
                .request
                .conservative_provider_egress_bytes(&self.provider_kind)
                .map_err(|_| failed)?
        {
            return Err(failed);
        }
        inference.estimated_bytes = bytes;
        inference.estimated_tokens = bytes;
        inference
            .sources
            .retain(|source| !replaced_sources.contains(source));

        self.request = request;
        self.transfers = transfers;
        self.replan_continuation = None;
        Ok(true)
    }
}
