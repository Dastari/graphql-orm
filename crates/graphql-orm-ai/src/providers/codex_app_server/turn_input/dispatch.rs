use base64::Engine as _;
use serde_json::{Value, json};

use super::super::constants::MAXIMUM_FRAME_BYTES;
use super::super::process::AiCodexAppServerLaunchedProcess;
use super::reference_delivery::CodexReferenceDelivery;
use super::types::AiCodexAppServerTurnInput;
use crate::{ProviderError, ProviderRequestContext};

impl AiCodexAppServerTurnInput {
    pub(in super::super) fn with_tool_result_context(
        mut self,
        context: &ProviderRequestContext,
    ) -> Result<Self, ProviderError> {
        self.tool_images = context.retained_tool_result_images().to_vec();
        self.source_delivery = context.tool_source_delivery_check();
        self.protocol_input()?;
        self.validate()?;
        Ok(self)
    }

    /// Revalidates original protected tool/image sources after process-pool queueing and
    /// immediately before actual `turn/start` transport. It never executes the original tool,
    /// renews action evidence or relies on a retained positive grant decision.
    ///
    /// # Errors
    /// Returns a safe error for unavailable/expired/revoked/cancelled historical sources.
    pub async fn authorize_tool_source_delivery(&self) -> Result<(), ProviderError> {
        if let Some(delivery) = &self.source_delivery {
            delivery.authorize().await?;
        }
        Ok(())
    }

    pub(in super::super) fn protocol_input(&self) -> Result<Vec<Value>, ProviderError> {
        let mut input = self
            .input
            .iter()
            .map(|text| json!({"type":"text","text":text}))
            .collect::<Vec<_>>();
        for image in &self.tool_images {
            input.push(json!({"type":"text","text":serde_json::to_string(&json!({"capturedObservation":true,"capturedAtMs":image.reference().captured_at_ms(),"actionExpiresAtMs":image.reference().action_expires_at_ms(),"retainedUntilMs":image.reference().retained_until_ms(),"actionEvidenceRenewed":false,"currentFieldDescribesOriginalCaptureOnly":true})).map_err(|_|ProviderError::ToolSourceUnavailable)?}));
            input.push(json!({"type":"image","url":format!("data:{};base64,{}",image.reference().mime(),base64::engine::general_purpose::STANDARD.encode(image.bytes()))}));
        }
        if self.tool_images.len() > 4
            || serde_json::to_vec(&input)
                .map_err(|_| ProviderError::ToolSourceUnavailable)?
                .len()
                > MAXIMUM_FRAME_BYTES.saturating_sub(4096)
        {
            return Err(ProviderError::ToolSourceUnavailable);
        }
        Ok(input)
    }
}

/// One Codex turn scoped to the current provider dispatch.
///
/// The ordinary turn input holds unavailable markers. The one-use reference
/// delivery borrows the dispatch's resolutions for this call only. A process
/// cannot keep the resolutions in its event stream or encode them into a frame
/// to write later.
pub struct AiCodexAppServerDispatchTurn<'a> {
    pub(in super::super) input: AiCodexAppServerTurnInput,
    pub(in super::super) delivery: Option<CodexReferenceDelivery<'a>>,
    pub(in super::super) process: Option<&'a AiCodexAppServerLaunchedProcess>,
}

impl std::fmt::Debug for AiCodexAppServerDispatchTurn<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerDispatchTurn")
            .field("input", &self.input)
            .finish_non_exhaustive()
    }
}

impl AiCodexAppServerDispatchTurn<'_> {
    /// Returns the ordinary turn for thread setup and admission.
    /// Its entity-reference input blocks contain unavailable markers.
    pub const fn input(&self) -> &AiCodexAppServerTurnInput {
        &self.input
    }
}

impl From<AiCodexAppServerTurnInput> for AiCodexAppServerDispatchTurn<'_> {
    fn from(input: AiCodexAppServerTurnInput) -> Self {
        Self {
            input,
            delivery: None,
            process: None,
        }
    }
}
