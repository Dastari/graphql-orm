//! Request dispatch and exact-reference file deletion execution for OpenAI.

use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName};
use serde_json::Value;

use super::super::transport::{bounded_json, insert_optional_header, valid_openai_file_id};
use super::files_config::OpenAiFileDeletionService;
use crate::{AiError, AiProviderFileDeletionRequest, AiProviderFileDeletionService, ProviderKind};

impl OpenAiFileDeletionService {
    fn request_headers(&self) -> Result<HeaderMap, AiError> {
        let mut headers = HeaderMap::new();
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-organization"),
            self.config.organization.as_deref(),
        )
        .map_err(|_| AiError::ProviderFailed)?;
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-project"),
            self.config.project.as_deref(),
        )
        .map_err(|_| AiError::ProviderFailed)?;
        Ok(headers)
    }

    pub(super) async fn send(
        &self,
        method: reqwest::Method,
        endpoint: &str,
    ) -> Result<reqwest::Response, AiError> {
        crate::providers::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            endpoint,
            self.config.timeout,
        )
        .await
        .map_err(|_| AiError::ProviderFailed)?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| AiError::ProviderFailed)?;
        let authorization = crate::providers::http::sensitive_bearer_secret(&secret)
            .map_err(|error| AiError::InvalidConfiguration(error.to_string()))?;
        self.client
            .request(method, endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .send()
            .await
            .map_err(|_| AiError::ProviderFailed)
    }
}

#[async_trait]
impl AiProviderFileDeletionService for OpenAiFileDeletionService {
    async fn delete_and_confirm_absent(
        &self,
        request: &AiProviderFileDeletionRequest,
    ) -> Result<(), AiError> {
        if request.provider_kind() != &ProviderKind::OpenAi
            || request.provider_profile_id() != self.provider_profile_id
            || request.artifact_kind() != "provider_file"
            || !valid_openai_file_id(request.provider_reference())
        {
            return Err(AiError::ProviderFailed);
        }
        let endpoint = format!("{}/{}", self.files_endpoint, request.provider_reference());
        let deletion = self.send(reqwest::Method::DELETE, &endpoint).await?;
        // A 404 is never proof of absence, not even after the recorded expiry:
        // a credential that now addresses another project receives the same
        // answer while the file still exists. Only an acknowledged delete
        // followed by a not-found retrieval confirms it.
        if !deletion.status().is_success() {
            return Err(AiError::ProviderFailed);
        }
        let acknowledgement = bounded_json(deletion).await?;
        if acknowledgement.get("id").and_then(Value::as_str) != Some(request.provider_reference())
            || acknowledgement.get("object").and_then(Value::as_str) != Some("file")
            || acknowledgement.get("deleted").and_then(Value::as_bool) != Some(true)
        {
            return Err(AiError::ProviderFailed);
        }

        let retrieval = self.send(reqwest::Method::GET, &endpoint).await?;
        if retrieval.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(AiError::ProviderFailed)
        }
    }
}
