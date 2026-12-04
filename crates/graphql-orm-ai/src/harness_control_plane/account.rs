//! Redacted harness account status and interactive login flow contracts.
//!
//! Raw OAuth tokens, refresh tokens, API keys, session cookies, and OAuth
//! callback codes are never persisted in the ORM database or returned by any
//! view in this module.

use std::collections::BTreeSet;
use std::fmt;

use agql_auth::AuthPrincipal;
use async_graphql::{Enum, SimpleObject};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::harness_text::is_control_or_format;
use crate::{AiError, AiScope};

use super::{
    AiHarnessAuthUrl, AiHarnessHttpsUrl, AiHarnessInstanceId, MAX_AI_HARNESS_CREDENTIAL_FIELDS,
    MAX_AI_HARNESS_SECRET_INPUT_BYTES, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES, validate_display_text,
    validate_driver_kind, validate_identifier, validate_instance_id,
    validate_optional_display_text, validate_timestamp,
};

/// External custody owner for a harness instance's credentials.
///
/// By ADR-0016 invariant, the ORM database is never a credential owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiHarnessCredentialOwner {
    /// Credentials live inside the harness's isolated profile directory.
    HarnessProfileDir,
    /// Credentials live inside an external host secret store.
    HostSecretStore,
    /// Credentials live inside the host operating-system keychain.
    OsKeychain,
    /// No credentials are stored for this instance.
    None,
}

/// Redacted account status for one harness instance.
///
/// Redacted by construction: contains no raw credential, token, refresh token,
/// cookie, or callback code fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessAccountStatusView {
    /// Stable isolated instance identifier.
    pub instance_id: String,
    /// Stable driver family identifier.
    pub driver_kind: String,
    /// Whether this instance currently has a signed-in external session.
    pub signed_in: bool,
    /// Redacted human-readable account label (for example handle or email).
    pub account_label: Option<String>,
    /// Redacted subscription/plan tier label (for example `pro`, `max`, `team`).
    pub plan_tier: Option<String>,
    /// External system that owns any credentials for this instance.
    pub credential_owner: AiHarnessCredentialOwner,
    /// Status check time in Unix seconds.
    pub checked_at: i64,
}

impl AiHarnessAccountStatusView {
    /// Validates identifiers, display labels, and timestamp bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on malformed fields or control chars.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_instance_id(&self.instance_id)?;
        validate_driver_kind(&self.driver_kind)?;
        validate_optional_display_text(self.account_label.as_deref(), "account label")?;
        validate_optional_display_text(self.plan_tier.as_deref(), "plan tier")?;
        validate_timestamp(self.checked_at, "checked_at")?;
        Ok(())
    }
}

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

/// Discriminator for a GraphQL-projected [`AiHarnessAuthInteractionView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiHarnessAuthInteractionKind {
    /// Browser navigation flow (strict `https://` or loopback `http://`).
    Browser,
    /// Device-code verification flow (strict `https://` plus user code).
    DeviceCode,
    /// Write-only credential field prompt.
    Credentials,
    /// Bounded, redacted terminal excerpt when explicitly enabled by the host.
    Terminal,
}

/// Input presentation kind for one interactive credential prompt field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiHarnessCredentialFieldKind {
    /// Masked write-only secret value (for example API key or token).
    Secret,
    /// Non-secret metadata value (for example workspace or account label).
    Text,
}

/// Descriptor for one field requested by a [`AiHarnessAuthInteraction::Credentials`]
/// prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessCredentialFieldDescriptor {
    /// Stable field identifier echoed in submissions.
    pub id: String,
    /// Human-readable field label.
    pub label: String,
    /// Whether the UI should mask the field as a secret.
    pub kind: AiHarnessCredentialFieldKind,
    /// Whether the field must be provided.
    pub required: bool,
    /// Optional non-secret placeholder hint.
    pub placeholder: Option<String>,
}

impl AiHarnessCredentialFieldDescriptor {
    /// Validates field identifier and display bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on empty, over-limit, or
    /// control-character fields.
    pub fn validate(&self) -> Result<(), AiError> {
        validate_identifier(&self.id, "credential field id")?;
        validate_display_text(&self.label, "credential field label")?;
        validate_optional_display_text(
            self.placeholder.as_deref(),
            "credential field placeholder",
        )?;
        Ok(())
    }
}

/// Typed, redacted interactive step inside an active harness login flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AiHarnessAuthInteraction {
    /// Browser login step validated by [`AiHarnessAuthUrl`] (`https://` or
    /// loopback-only `http://` without userinfo).
    Browser {
        /// Validated authorization URL.
        url: AiHarnessAuthUrl,
        /// Whether the UI must prompt for explicit user confirmation first.
        requires_consent: bool,
        /// Whether the flow accepts a manual OAuth callback submission.
        accepts_callback: bool,
    },
    /// Device-code login step validated by [`AiHarnessHttpsUrl`] (`https://`
    /// only without userinfo).
    DeviceCode {
        /// Validated `https://` verification URL.
        url: AiHarnessHttpsUrl,
        /// Short user-facing verification code (never an access/refresh token).
        user_code: String,
    },
    /// Write-only credential input prompt.
    Credentials {
        /// Bounded list of credential field descriptors.
        fields: Vec<AiHarnessCredentialFieldDescriptor>,
    },
    /// Bounded, redacted terminal excerpt when explicitly enabled by the host.
    Terminal {
        /// Bounded, redacted terminal output excerpt.
        redacted_output_excerpt: String,
        /// Whether older output was truncated to stay within the byte ceiling.
        truncated: bool,
    },
}

impl AiHarnessAuthInteraction {
    /// Validates interaction URLs, field uniqueness, and output ceilings.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] on invalid URLs, invalid user code,
    /// empty/duplicate/over-limit credential fields, NUL bytes, or terminal
    /// excerpts exceeding [`MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES`].
    pub fn validate(&self) -> Result<(), AiError> {
        match self {
            Self::Browser { url, .. } => {
                AiHarnessAuthUrl::parse(url.as_str())?;
                Ok(())
            }
            Self::DeviceCode { url, user_code } => {
                AiHarnessHttpsUrl::parse(url.as_str())?;
                if user_code.trim().is_empty()
                    || user_code.len() > 64
                    || user_code.chars().any(is_control_or_format)
                {
                    return Err(AiError::InvalidInput(
                        "invalid AI harness device user code".to_owned(),
                    ));
                }
                Ok(())
            }
            Self::Credentials { fields } => {
                if fields.is_empty() || fields.len() > MAX_AI_HARNESS_CREDENTIAL_FIELDS {
                    return Err(AiError::InvalidInput(
                        "AI harness credential prompt must contain 1..=16 fields".to_owned(),
                    ));
                }
                let mut seen = BTreeSet::new();
                for field in fields {
                    field.validate()?;
                    if !seen.insert(field.id.as_str()) {
                        return Err(AiError::InvalidInput(
                            "duplicate AI harness credential field id".to_owned(),
                        ));
                    }
                }
                Ok(())
            }
            Self::Terminal {
                redacted_output_excerpt,
                truncated: _,
            } => {
                if redacted_output_excerpt.len() > MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES
                    || redacted_output_excerpt
                        .chars()
                        .any(|ch| is_control_or_format(ch) && !matches!(ch, '\n' | '\t'))
                {
                    return Err(AiError::InvalidInput(
                        "invalid AI harness terminal auth excerpt".to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }

    /// Projects this interaction into its GraphQL view.
    pub fn to_view(&self) -> AiHarnessAuthInteractionView {
        match self {
            Self::Browser {
                url,
                requires_consent,
                accepts_callback,
            } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::Browser,
                url: Some(url.as_str().to_owned()),
                requires_consent: Some(*requires_consent),
                accepts_callback: Some(*accepts_callback),
                user_code: None,
                fields: Vec::new(),
                redacted_output_excerpt: None,
                truncated: None,
            },
            Self::DeviceCode { url, user_code } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::DeviceCode,
                url: Some(url.as_str().to_owned()),
                requires_consent: None,
                accepts_callback: None,
                user_code: Some(user_code.clone()),
                fields: Vec::new(),
                redacted_output_excerpt: None,
                truncated: None,
            },
            Self::Credentials { fields } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::Credentials,
                url: None,
                requires_consent: None,
                accepts_callback: None,
                user_code: None,
                fields: fields.clone(),
                redacted_output_excerpt: None,
                truncated: None,
            },
            Self::Terminal {
                redacted_output_excerpt,
                truncated,
            } => AiHarnessAuthInteractionView {
                kind: AiHarnessAuthInteractionKind::Terminal,
                url: None,
                requires_consent: None,
                accepts_callback: None,
                user_code: None,
                fields: Vec::new(),
                redacted_output_excerpt: Some(redacted_output_excerpt.clone()),
                truncated: Some(*truncated),
            },
        }
    }
}

/// GraphQL view of one [`AiHarnessAuthInteraction`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiHarnessAuthInteractionView {
    /// Interaction discriminator.
    pub kind: AiHarnessAuthInteractionKind,
    /// Validated authorization or device-verification URL.
    pub url: Option<String>,
    /// Whether the browser interaction requires explicit user consent.
    pub requires_consent: Option<bool>,
    /// Whether the browser interaction accepts manual callback completion.
    pub accepts_callback: Option<bool>,
    /// Short device-code verification code.
    pub user_code: Option<String>,
    /// Credential field descriptors for `CREDENTIALS` prompts.
    pub fields: Vec<AiHarnessCredentialFieldDescriptor>,
    /// Bounded redacted terminal excerpt for `TERMINAL` interactions.
    pub redacted_output_excerpt: Option<String>,
    /// Whether older terminal excerpt bytes were truncated.
    pub truncated: Option<bool>,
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
    /// Exposed to [`super::AiHarnessControlPlaneAction::ReadAccountStatus`]
    /// callers via [`Self::to_status_only_view`]. Drivers must **never** put
    /// URLs, device user codes, credential prompts, or terminal output in this
    /// field; live sign-in material belongs exclusively in the
    /// [`super::AiHarnessControlPlaneAction::ManageAccountAuth`]-gated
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
    /// Callers must authorize [`super::AiHarnessControlPlaneAction::ManageAccountAuth`]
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
    /// only for [`super::AiHarnessControlPlaneAction::ReadAccountStatus`].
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

/// Write-only OAuth callback submission wrapped in [`SecretString`].
///
/// The payload is redacted from [`fmt::Debug`] and must never be persisted in
/// the ORM database or echoed in GraphQL responses.
pub struct AiHarnessAuthCallbackSubmission {
    flow_id: String,
    callback_payload: SecretString,
}

impl fmt::Debug for AiHarnessAuthCallbackSubmission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiHarnessAuthCallbackSubmission")
            .field("flow_id", &self.flow_id)
            .field("callback_payload", &"[REDACTED]")
            .finish()
    }
}

impl AiHarnessAuthCallbackSubmission {
    /// Creates a validated write-only callback submission.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `flow_id` is invalid or
    /// `callback_payload` is empty, contains control characters, or exceeds
    /// [`MAX_AI_HARNESS_SECRET_INPUT_BYTES`].
    pub fn new(
        flow_id: impl Into<String>,
        callback_payload: SecretString,
    ) -> Result<Self, AiError> {
        let flow_id = flow_id.into();
        validate_identifier(&flow_id, "auth flow id")?;
        let raw = callback_payload.expose_secret();
        if raw.trim().is_empty()
            || raw.len() > MAX_AI_HARNESS_SECRET_INPUT_BYTES
            || raw.chars().any(char::is_control)
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness auth callback payload".to_owned(),
            ));
        }
        Ok(Self {
            flow_id,
            callback_payload,
        })
    }

    /// Server-minted auth flow identifier.
    pub fn flow_id(&self) -> &str {
        &self.flow_id
    }

    /// Secret callback payload for external OAuth completion only.
    pub fn callback_payload(&self) -> &SecretString {
        &self.callback_payload
    }
}

/// One write-only credential entry wrapped in [`SecretString`].
///
/// Redacted from [`fmt::Debug`] and never persisted in the ORM database.
pub struct AiHarnessAuthCredentialEntry {
    field_id: String,
    value: SecretString,
}

impl fmt::Debug for AiHarnessAuthCredentialEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiHarnessAuthCredentialEntry")
            .field("field_id", &self.field_id)
            .field("value", &"[REDACTED]")
            .finish()
    }
}

impl AiHarnessAuthCredentialEntry {
    /// Creates a validated write-only credential entry.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] if `field_id` is invalid or `value`
    /// is empty, contains NUL/control characters, or exceeds
    /// [`MAX_AI_HARNESS_SECRET_INPUT_BYTES`].
    pub fn new(field_id: impl Into<String>, value: SecretString) -> Result<Self, AiError> {
        let field_id = field_id.into();
        validate_identifier(&field_id, "credential field id")?;
        let raw = value.expose_secret();
        if raw.is_empty()
            || raw.len() > MAX_AI_HARNESS_SECRET_INPUT_BYTES
            || raw.chars().any(char::is_control)
        {
            return Err(AiError::InvalidInput(
                "invalid AI harness credential value".to_owned(),
            ));
        }
        Ok(Self { field_id, value })
    }

    /// Field identifier matching [`AiHarnessCredentialFieldDescriptor::id`].
    pub fn field_id(&self) -> &str {
        &self.field_id
    }

    /// Secret field value for external credential custody only.
    pub fn value(&self) -> &SecretString {
        &self.value
    }
}

/// Host-owned redacted account status and interactive login service.
///
/// [`super::AiHarnessQueryRoot`] and [`super::AiHarnessMutationRoot`] enforce
/// [`super::AiHarnessControlPlaneAccessPolicy`] before calling this trait, and
/// omit live `interaction` sign-in material from `aiHarnessAuthFlow` unless
/// the principal is also authorized for
/// [`super::AiHarnessControlPlaneAction::ManageAccountAuth`]. Implementations
/// should still enforce authorization directly as defense in depth, serialize
/// credential-mutating operations per instance (see
/// [`super::AiHarnessInstanceLockRegistry`]), keep all credentials strictly
/// external (never in the ORM database), and invalidate cached account and
/// quota snapshots when authentication completes or signs out.
///
/// # `status_message` contract
///
/// Drivers must **never** place URLs, device user codes, credential prompts,
/// or terminal output in [`AiHarnessAuthFlowState::status_message`]. That
/// field is forwarded to [`super::AiHarnessControlPlaneAction::ReadAccountStatus`]
/// principals via [`AiHarnessAuthFlowState::to_status_only_view`]; all live
/// sign-in material belongs exclusively in the
/// [`super::AiHarnessControlPlaneAction::ManageAccountAuth`]-gated
/// [`AiHarnessAuthFlowState::interaction`] field. Driver tests can call
/// [`AiHarnessAuthFlowState::validate_status_message_contract`] to verify
/// generated states.
#[async_trait]
pub trait AiHarnessAccountService: Send + Sync {
    /// Returns the redacted account status for one harness instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::NotFound`]
    /// when unknown, or another [`AiError`] on failure.
    async fn account_status(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError>;

    /// Returns the redacted interactive auth-flow state for one instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::NotFound`]
    /// when unknown, or another [`AiError`] on failure.
    async fn auth_flow_state(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError>;

    /// Starts a redacted interactive login flow for one instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::Conflict`]
    /// when another credential-mutating operation is already active, or another
    /// [`AiError`] on failure.
    async fn start_auth_flow(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError>;

    /// Completes a browser auth interaction using a write-only callback
    /// submission.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::Conflict`]
    /// on stale/mismatched flow state, or another [`AiError`] on failure.
    async fn submit_auth_callback(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        submission: AiHarnessAuthCallbackSubmission,
    ) -> Result<AiHarnessAuthFlowState, AiError>;

    /// Submits write-only credential fields for an active credential prompt.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::Conflict`]
    /// on stale/mismatched flow state, or another [`AiError`] on failure.
    async fn submit_auth_credentials(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: String,
        entries: Vec<AiHarnessAuthCredentialEntry>,
    ) -> Result<AiHarnessAuthFlowState, AiError>;

    /// Cancels an active authentication flow for one instance.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::NotFound`]
    /// when unknown, or another [`AiError`] on failure.
    async fn cancel_auth_flow(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: Option<String>,
    ) -> Result<AiHarnessAuthFlowState, AiError>;

    /// Signs out one harness instance, revoking/clearing external credentials
    /// and invalidating cached account and quota snapshots.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when unauthorized, [`AiError::Conflict`]
    /// when another mutation is in flight, or another [`AiError`] on failure.
    async fn sign_out(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError>;
}
