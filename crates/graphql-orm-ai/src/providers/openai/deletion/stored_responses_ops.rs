//! Exact-reference stored-response deletion execution for OpenAI.

use async_trait::async_trait;
use serde_json::Value;

use super::super::transport::{bounded_json, valid_provider_identifier};
use super::stored_responses_config::{
    OpenAiStoredResponseDeletion, OpenAiStoredResponseDeletionService,
};
use crate::{AiError, ProviderKind};

impl OpenAiStoredResponseDeletionService {
    /// Deletes one stored response and confirms the result.
    ///
    /// Sends `DELETE` for the exact identifier, requires an acknowledgement
    /// naming that identifier with `deleted: true`, then requires a retrieval
    /// to return not-found. The identifier is never logged or placed in an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a value that is not an OpenAI
    /// response identifier, and [`AiError::ProviderFailed`] when the request
    /// fails, the acknowledgement does not match, or the response is still
    /// retrievable afterwards. A failed attempt may be retried.
    pub async fn delete_and_confirm_absent(
        &self,
        response_id: &str,
    ) -> Result<OpenAiStoredResponseDeletion, AiError> {
        if !valid_provider_identifier(response_id, "resp_") {
            return Err(AiError::InvalidInput(
                "invalid OpenAI response identifier".to_owned(),
            ));
        }
        let endpoint = format!("{}/{response_id}", self.transport.files_endpoint);
        let deletion = self
            .transport
            .send(reqwest::Method::DELETE, &endpoint)
            .await?;
        if deletion.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(OpenAiStoredResponseDeletion::NotFoundUnconfirmed);
        }
        if !deletion.status().is_success() {
            return Err(AiError::ProviderFailed);
        }
        let acknowledgement = bounded_json(deletion).await?;
        if acknowledgement.get("id").and_then(Value::as_str) != Some(response_id)
            || acknowledgement.get("deleted").and_then(Value::as_bool) != Some(true)
        {
            return Err(AiError::ProviderFailed);
        }
        let retrieval = self.transport.send(reqwest::Method::GET, &endpoint).await?;
        if retrieval.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(OpenAiStoredResponseDeletion::DeletedAndConfirmedAbsent)
        } else {
            Err(AiError::ProviderFailed)
        }
    }
}

#[async_trait]
impl crate::AiStoredProviderResponseDeletionService for OpenAiStoredResponseDeletionService {
    async fn delete_and_confirm_absent(
        &self,
        request: &crate::AiStoredProviderResponseDeletionRequest,
    ) -> Result<(), AiError> {
        if request.provider_kind() != &ProviderKind::OpenAi
            || self.provider_profile_id.as_deref() != Some(request.provider_profile_id())
        {
            // Nothing is sent: this adapter does not own the request.
            return Err(AiError::InvalidConfiguration(
                "stored-response deletion boundary does not own this profile".to_owned(),
            ));
        }
        match Self::delete_and_confirm_absent(self, request.provider_response_id()).await? {
            OpenAiStoredResponseDeletion::DeletedAndConfirmedAbsent => Ok(()),
            OpenAiStoredResponseDeletion::NotFoundUnconfirmed => Err(AiError::ProviderFailed),
        }
    }
}
