//! Host-owned account status and interactive login service trait.

use agql_auth::AuthPrincipal;
use async_trait::async_trait;

use crate::{AiError, AiScope};

use super::super::AiHarnessInstanceId;
use super::flow_state::AiHarnessAuthFlowState;
use super::status::AiHarnessAccountStatusView;
use super::submissions::{AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry};

/// Host-owned redacted account status and interactive login service.
///
/// [`super::super::AiHarnessQueryRoot`] and [`super::super::AiHarnessMutationRoot`] enforce
/// [`super::super::AiHarnessControlPlaneAccessPolicy`] before calling this trait, and
/// omit live `interaction` sign-in material from `aiHarnessAuthFlow` unless
/// the principal is also authorized for
/// [`super::super::AiHarnessControlPlaneAction::ManageAccountAuth`]. Implementations
/// should still enforce authorization directly as defense in depth, serialize
/// credential-mutating operations per instance (see
/// [`super::super::AiHarnessInstanceLockRegistry`]), keep all credentials strictly
/// external (never in the ORM database), and invalidate cached account and
/// quota snapshots when authentication completes or signs out.
///
/// # `status_message` contract
///
/// Drivers must **never** place URLs, device user codes, credential prompts,
/// or terminal output in [`AiHarnessAuthFlowState::status_message`]. That
/// field is forwarded to [`super::super::AiHarnessControlPlaneAction::ReadAccountStatus`]
/// principals via [`AiHarnessAuthFlowState::to_status_only_view`]; all live
/// sign-in material belongs exclusively in the
/// [`super::super::AiHarnessControlPlaneAction::ManageAccountAuth`]-gated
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
