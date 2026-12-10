//! Interactive harness authentication flow state machine and GraphQL view.

use async_graphql::{Enum, SimpleObject};
use serde::{Deserialize, Serialize};

use crate::AiError;

use super::super::{
    validate_driver_kind, validate_identifier, validate_instance_id,
    validate_optional_display_text, validate_timestamp,
};
use super::interaction::{AiHarnessAuthInteraction, AiHarnessAuthInteractionView};

/// State of an interactive harness authentication flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiHarnessAuthFlowStatus {
    /// No authentication flow is active.
    Idle,
    /// Flow initialization is in progress.
    Starting,
    /// Flow is waiting on a typed redacted user interaction.
    Waiting,
    /// Flow is verifying submitted callback or credentials externally.
    Verifying,
    /// Flow completed and external credentials are stored.
    Succeeded,
    /// Flow failed (details are redacted in `status_message`).
    Failed,
    /// Flow was cancelled by the caller or timed out.
    Cancelled,
}

/// Redacted state of one harness authentication flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiHarnessAuthFlowState {
    /// Opaque server-minted flow handle when a flow is active or recently finished.
    pub flow_id: Option<String>,
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Current state-machine status.
    pub status: AiHarnessAuthFlowStatus,
    /// Active redacted interaction when `status` is `Waiting` (or bounded
    /// terminal excerpt while `Starting`/`Verifying`).
    pub interaction: Option<AiHarnessAuthInteraction>,
    /// Redacted human-readable status or failure summary.
    ///
    /// Exposed to [`super::super::AiHarnessControlPlaneAction::ReadAccountStatus`]
    /// callers via [`Self::to_status_only_view`]. Drivers must **never** put
    /// URLs, device user codes, credential prompts, or terminal output in this
    /// field; live sign-in material belongs exclusively in the
    /// [`super::super::AiHarnessControlPlaneAction::ManageAccountAuth`]-gated
    /// [`Self::interaction`] field.
    pub status_message: Option<String>,
    /// Last state transition timestamp in Unix seconds.
    pub updated_at: i64,
}

impl AiHarnessAuthFlowState {
    /// Validates identifiers, state-machine invariants, status-message
    /// sign-in-material exclusions, and nested interaction.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on malformed fields/interactions,
    /// when `status_message` violates [`Self::validate_status_message_contract`],
    /// or when a terminal/idle flow carries an active interactive prompt.
    pub fn validate(&self) -> Result<(), AiError> {
        if let Some(flow_id) = &self.flow_id {
            validate_identifier(flow_id, "auth flow id")?;
        }
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_optional_display_text(self.status_message.as_deref(), "auth status message")?;
        validate_timestamp(self.updated_at, "updated_at")?;
        if let Some(interaction) = &self.interaction {
            interaction.validate()?;
            let allowed_in_state = match self.status {
                AiHarnessAuthFlowStatus::Waiting => true,
                AiHarnessAuthFlowStatus::Starting | AiHarnessAuthFlowStatus::Verifying => {
                    matches!(interaction, AiHarnessAuthInteraction::Terminal { .. })
                }
                AiHarnessAuthFlowStatus::Idle
                | AiHarnessAuthFlowStatus::Succeeded
                | AiHarnessAuthFlowStatus::Failed
                | AiHarnessAuthFlowStatus::Cancelled => false,
            };
            if !allowed_in_state {
                return Err(AiError::InvalidInput(
                    "AI harness auth interaction is not permitted in this flow state".to_owned(),
                ));
            }
        }
        self.validate_status_message_contract()?;
        Ok(())
    }

    /// Deterministically checks that `status_message` does not contain URLs
    /// (`http://` / `https://`) or echo active sign-in material from
    /// [`Self::interaction`] (browser/device URLs, device `user_code`, or
    /// terminal excerpts).
    ///
    /// This helper performs deterministic contract checking (not heuristic
    /// redaction) and is invoked automatically by [`Self::validate`]. Driver
    /// contract tests may also call it directly. It cannot detect arbitrary
    /// free-text prompts or unlisted secrets, so drivers remain responsible
    /// for never placing sign-in material in `status_message`.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `status_message` contains an
    /// `http://` or `https://` URL or echoes active `interaction` material.
    pub fn validate_status_message_contract(&self) -> Result<(), AiError> {
        let Some(message) = self.status_message.as_deref() else {
            return Ok(());
        };
        let lower_message = message.to_ascii_lowercase();
        if lower_message.contains("http://") || lower_message.contains("https://") {
            return Err(AiError::InvalidInput(
                "AI harness auth status_message must not contain URLs".to_owned(),
            ));
        }
        match &self.interaction {
            Some(AiHarnessAuthInteraction::Browser { url, .. }) => {
                if lower_message.contains(&url.as_str().to_ascii_lowercase()) {
                    return Err(AiError::InvalidInput(
                        "AI harness auth status_message must not echo interaction sign-in material"
                            .to_owned(),
                    ));
                }
            }
            Some(AiHarnessAuthInteraction::DeviceCode { url, user_code }) => {
                let code_trimmed = user_code.trim();
                if lower_message.contains(&url.as_str().to_ascii_lowercase())
                    || (!code_trimmed.is_empty()
                        && lower_message.contains(&code_trimmed.to_ascii_lowercase()))
                {
                    return Err(AiError::InvalidInput(
                        "AI harness auth status_message must not echo interaction sign-in material"
                            .to_owned(),
                    ));
                }
            }
            Some(AiHarnessAuthInteraction::Terminal {
                redacted_output_excerpt,
                ..
            }) => {
                let excerpt = redacted_output_excerpt.trim();
                if !excerpt.is_empty()
                    && (message.trim() == excerpt
                        || (excerpt.len() >= 8 && message.contains(excerpt)))
                {
                    return Err(AiError::InvalidInput(
                        "AI harness auth status_message must not echo terminal output".to_owned(),
                    ));
                }
            }
            Some(AiHarnessAuthInteraction::Credentials { .. }) | None => {}
        }
        Ok(())
    }

    /// Projects this auth flow state into its full GraphQL view, including
    /// live interactive sign-in material.
    ///
    /// Callers must authorize [`super::super::AiHarnessControlPlaneAction::ManageAccountAuth`]
    /// before exposing the returned view; read-only callers must use
    /// [`Self::to_status_only_view`].
    pub fn to_view(&self) -> AiHarnessAuthFlowStateView {
        AiHarnessAuthFlowStateView {
            flow_id: self.flow_id.clone(),
            instance_id: self.instance_id.clone(),
            driver_kind: self.driver_kind.clone(),
            status: self.status,
            interaction: self
                .interaction
                .as_ref()
                .map(AiHarnessAuthInteraction::to_view),
            status_message: self.status_message.clone(),
            updated_at: self.updated_at,
        }
    }

    /// Projects this auth flow state without live interactive sign-in material
    /// (`interaction` is always `None`), suitable for principals authorized
    /// only for [`super::super::AiHarnessControlPlaneAction::ReadAccountStatus`].
    ///
    /// Because `status_message` is forwarded unchanged to read-only callers,
    /// drivers must never place URLs, device user codes, credential prompts,
    /// or terminal output in `status_message`.
    pub fn to_status_only_view(&self) -> AiHarnessAuthFlowStateView {
        AiHarnessAuthFlowStateView {
            flow_id: self.flow_id.clone(),
            instance_id: self.instance_id.clone(),
            driver_kind: self.driver_kind.clone(),
            status: self.status,
            interaction: None,
            status_message: self.status_message.clone(),
            updated_at: self.updated_at,
        }
    }
}

/// GraphQL view of one [`AiHarnessAuthFlowState`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessAuthFlowStateView {
    /// Opaque server-minted flow handle.
    pub flow_id: Option<String>,
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Current state-machine status.
    pub status: AiHarnessAuthFlowStatus,
    /// Active redacted interaction, if any.
    pub interaction: Option<AiHarnessAuthInteractionView>,
    /// Redacted human-readable status or failure summary (visible to
    /// `ReadAccountStatus` callers). Drivers must never put URLs, device user
    /// codes, credential prompts, or terminal output in this field; live
    /// sign-in material belongs only in the `ManageAccountAuth`-gated
    /// `interaction` field.
    pub status_message: Option<String>,
    /// Last state transition timestamp in Unix seconds.
    pub updated_at: i64,
}
