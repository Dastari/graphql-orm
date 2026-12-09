//! Next-turn continuation construction and entity-reference redaction.

use super::AiProviderCallResult;
use crate::{
    AiError, ModelContinuation, ModelContinuationMode, ModelConversationMessage,
    ModelConversationToolCall, ModelInputBlock, ProviderEvent,
};

impl AiProviderCallResult {
    /// Returns an explicit stateful continuation for a tool-requesting turn.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ProviderFailed`] unless the turn requested at least
    /// one tool and emitted a bounded provider response identifier.
    pub fn continuation(&self) -> Result<ModelContinuation, AiError> {
        if self.tool_calls.is_empty() {
            return Err(AiError::ProviderFailed);
        }
        let response_id = self
            .provider_response_id
            .clone()
            .ok_or(AiError::ProviderFailed)?;
        Ok(ModelContinuation::ProviderResponse { response_id })
    }

    /// The continuation for the next provider turn.
    ///
    /// Its replayed history holds entity-reference handles only. The request
    /// snapshot it is built from never held resolved data; the reduction is
    /// applied again here, at the one place history is built, so nothing but
    /// a handle can be checkpointed, parked or replayed. The next dispatch
    /// resolves the handles again.
    pub(crate) fn next_continuation(&self) -> Result<ModelContinuation, AiError> {
        let mut continuation = self.next_unredacted_continuation()?;
        crate::entity_references::redact_model_continuation(&mut continuation);
        Ok(continuation)
    }

    fn next_unredacted_continuation(&self) -> Result<ModelContinuation, AiError> {
        if self.tool_calls.is_empty() {
            return Err(AiError::ProviderFailed);
        }
        match self.request_snapshot.continuation_mode {
            ModelContinuationMode::ProviderRetained => self.continuation(),
            ModelContinuationMode::StatelessReplay => {
                let (instructions, mut messages) = match &self.request_snapshot.continuation {
                    None => {
                        if self.request_snapshot.input.is_empty()
                            || self.request_snapshot.input.iter().any(|block| {
                                !matches!(
                                    block,
                                    ModelInputBlock::Text { .. } | ModelInputBlock::Json { .. }
                                )
                            })
                        {
                            return Err(AiError::Conflict);
                        }
                        (
                            self.request_snapshot.instructions.clone(),
                            vec![ModelConversationMessage::User {
                                content: self.request_snapshot.input.clone(),
                            }],
                        )
                    }
                    Some(ModelContinuation::StatelessConversation {
                        instructions,
                        messages,
                    }) => {
                        let mut messages = messages.clone();
                        let calls = match messages.last() {
                            Some(ModelConversationMessage::Assistant { tool_calls, .. }) => {
                                tool_calls.clone()
                            }
                            _ => return Err(AiError::Conflict),
                        };
                        if calls.len() != self.request_snapshot.input.len() {
                            return Err(AiError::Conflict);
                        }
                        for (call, input) in calls.iter().zip(&self.request_snapshot.input) {
                            let ModelInputBlock::ToolResult {
                                call_id,
                                tool_id,
                                output,
                            } = input
                            else {
                                return Err(AiError::Conflict);
                            };
                            if call_id != &call.call_id || tool_id != &call.tool_id {
                                return Err(AiError::Conflict);
                            }
                            messages.push(ModelConversationMessage::Tool {
                                call_id: call_id.clone(),
                                tool_id: tool_id.clone(),
                                provider_name: call.provider_name.clone(),
                                output: output.clone(),
                            });
                        }
                        (instructions.clone(), messages)
                    }
                    Some(ModelContinuation::ProviderResponse { .. }) => {
                        return Err(AiError::Conflict);
                    }
                };
                let mut content = String::new();
                for event in &self.events {
                    if let ProviderEvent::TextDelta { text } = event {
                        content
                            .try_reserve(text.len())
                            .map_err(|_| AiError::PersistenceFailed)?;
                        content.push_str(text);
                    }
                }
                let tool_calls = self
                    .tool_calls
                    .iter()
                    .map(|call| ModelConversationToolCall {
                        call_id: call.call_id.clone(),
                        tool_id: call.tool_id.as_str().to_owned(),
                        provider_name: call.provider_name.clone(),
                        tool_fingerprint: call.tool_fingerprint.clone(),
                        arguments: call.arguments.clone(),
                    })
                    .collect();
                messages.push(ModelConversationMessage::Assistant {
                    content,
                    tool_calls,
                });
                Ok(ModelContinuation::StatelessConversation {
                    instructions,
                    messages,
                })
            }
        }
    }
}
