//! Preauthorization, disclosure enforcement, and preview projection for admitted tool calls.

use crate::{
    AiApplicationToolFailureCode, AiBrowserResultPreviewPolicy, AiContentProtectionPolicy, AiError,
    AiRunId, AiToolCallId, AiToolCallResultPreviewView, AiToolDescriptor, AiToolId,
    AiToolPreauthorization, DataClassification, GraphqlInvocationContext, ToolGraphqlRequest,
};

use super::admission::AdmittedToolCallPreview;
use super::helpers::{
    classification_name, extract_exact_result, extract_safe_failure, json_shape,
    parse_classification, protection_context,
};
use super::service::OrmAiToolCallResultPreviewService;

struct PreparedToolPreview<'a> {
    tool_id: AiToolId,
    descriptor: &'a AiToolDescriptor,
    preview_policy: AiBrowserResultPreviewPolicy,
    request: ToolGraphqlRequest,
    preauthorization: AiToolPreauthorization,
}

impl OrmAiToolCallResultPreviewService {
    pub(super) async fn build_preview(
        &self,
        admitted: AdmittedToolCallPreview,
    ) -> Result<Option<AiToolCallResultPreviewView>, AiError> {
        let tool_id = AiToolId::parse(admitted.call.tool_id.clone())?;
        let descriptor = self
            .runtime
            .tool_catalog()
            .descriptor(&tool_id)
            .filter(|descriptor| descriptor.fingerprint == admitted.call.tool_fingerprint)
            .ok_or(AiError::Forbidden)?;
        let preview_policy = match descriptor.browser_result_preview {
            Some(policy) => policy,
            None => return Ok(None),
        };
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(admitted.current.principal(), &admitted.scope)
            .await?;
        if !policy.ready || policy.scope != admitted.scope {
            return Err(AiError::RuntimeNotReady);
        }
        let arguments = self
            .open(
                &policy,
                protection_context(admitted.call.id, "protected_arguments", &admitted.scope),
                admitted
                    .call
                    .protected_arguments
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables: arguments,
            invocation: GraphqlInvocationContext {
                run_id: AiRunId(admitted.run_id),
                tool_call_id: AiToolCallId(admitted.call.id),
                scope: admitted.scope.clone(),
                correlation_id: admitted
                    .call
                    .correlation_id
                    .clone()
                    .ok_or(AiError::PersistenceFailed)?,
                causation_id: admitted
                    .call
                    .causation_id
                    .clone()
                    .ok_or(AiError::PersistenceFailed)?,
                delegation_reference: admitted.call.delegation_reference.clone(),
                idempotency_key: admitted.call.idempotency_key.clone(),
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_tool(&admitted.requested_reference, &tool_id, &request)
            .await?;
        if preauthorization.principal().reference() != &admitted.requested_reference {
            return Err(AiError::ReauthorizationFailed);
        }
        let arguments = self
            .project_arguments(
                preauthorization.principal(),
                &admitted.scope,
                descriptor,
                &request.variables,
            )
            .await?;
        if let Some(code) = admitted.safe_failure {
            return self
                .safe_failure_preview(admitted, &policy, code, arguments)
                .await;
        }
        let prepared = PreparedToolPreview {
            tool_id,
            descriptor,
            preview_policy,
            request,
            preauthorization,
        };
        self.successful_result_preview(&admitted, &policy, &prepared, arguments)
            .await
    }

    async fn safe_failure_preview(
        &self,
        admitted: AdmittedToolCallPreview,
        policy: &AiContentProtectionPolicy,
        code: AiApplicationToolFailureCode,
        arguments: Option<serde_json::Value>,
    ) -> Result<Option<AiToolCallResultPreviewView>, AiError> {
        let classification = parse_classification(
            admitted
                .call
                .result_classification
                .as_deref()
                .ok_or(AiError::PersistenceFailed)?,
        )?;
        if classification != DataClassification::Public {
            return Err(AiError::PersistenceFailed);
        }
        let stored = self
            .open(
                policy,
                protection_context(admitted.call.id, "protected_result", &admitted.scope),
                admitted
                    .call
                    .protected_result
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let preview = extract_safe_failure(&stored, code)?;
        Ok(Some(AiToolCallResultPreviewView {
            session_id: admitted.session_id,
            run_id: admitted.run_id,
            tool_call_id: admitted.call.id,
            tool_id: admitted.call.tool_id,
            classification: classification_name(classification).to_owned(),
            arguments: arguments.map(async_graphql::Json),
            preview: async_graphql::Json(preview),
        }))
    }

    async fn successful_result_preview(
        &self,
        admitted: &AdmittedToolCallPreview,
        policy: &AiContentProtectionPolicy,
        prepared: &PreparedToolPreview<'_>,
        arguments: Option<serde_json::Value>,
    ) -> Result<Option<AiToolCallResultPreviewView>, AiError> {
        let disclosure = self
            .runtime
            .tool_catalog()
            .disclosure_schema(&prepared.tool_id)
            .filter(|schema| {
                admitted.call.disclosure_schema_fingerprint.as_deref()
                    == Some(schema.fingerprint.as_str())
            })
            .ok_or(AiError::Forbidden)?;
        let classification = parse_classification(
            admitted
                .call
                .result_classification
                .as_deref()
                .ok_or(AiError::PersistenceFailed)?,
        )?;
        if classification > prepared.preview_policy.maximum_classification {
            return Ok(None);
        }
        let stored = self
            .open(
                policy,
                protection_context(admitted.call.id, "protected_result", &admitted.scope),
                admitted
                    .call
                    .protected_result
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let result = extract_exact_result(&stored)?;
        let Some(preview) = self
            .authorizer
            .authorize_and_project(
                prepared.preauthorization.principal(),
                &admitted.scope,
                prepared.descriptor,
                &prepared.request,
                result,
            )
            .await?
        else {
            return Ok(None);
        };
        let evaluation = disclosure
            .evaluate(&preview)
            .map_err(|_| AiError::Forbidden)?;
        if evaluation.maximum_classification > prepared.preview_policy.maximum_classification
            || serde_json::to_vec(&preview)
                .map_err(|_| AiError::PersistenceFailed)?
                .len()
                > usize::try_from(prepared.preview_policy.maximum_bytes).map_err(|_| {
                    AiError::InvalidConfiguration("invalid preview bound".to_owned())
                })?
        {
            return Err(AiError::Forbidden);
        }
        let (depth, records) = json_shape(&preview, 0)?;
        if depth > usize::from(prepared.preview_policy.maximum_depth)
            || records > u64::from(prepared.preview_policy.maximum_records)
        {
            return Err(AiError::Forbidden);
        }
        Ok(Some(AiToolCallResultPreviewView {
            session_id: admitted.session_id,
            run_id: admitted.run_id,
            tool_call_id: admitted.call.id,
            tool_id: prepared.descriptor.id.as_str().to_owned(),
            classification: classification_name(classification).to_owned(),
            arguments: arguments.map(async_graphql::Json),
            preview: async_graphql::Json(preview),
        }))
    }
}
