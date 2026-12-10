//! Request admission, principal rehydration, ownership checks, and tool-call eligibility.

use agql_auth::{AuthPrincipal, PrincipalReference, ResolvedPrincipal};
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::orm_support::{map_orm, principal_identity, record_scope};
use crate::persistence::{AiRunRecord, AiSessionRecord, AiToolCallRecord};
use crate::{
    AiApplicationToolFailureCode, AiError, AiScope, AiSessionAction, AiSessionId,
    AiToolCallResultPreviewInput,
};

use super::helpers::application_tool_failure_code;
use super::service::OrmAiToolCallResultPreviewService;

pub(super) struct AdmittedToolCallPreview {
    pub(super) requested_reference: PrincipalReference,
    pub(super) current: ResolvedPrincipal,
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) scope: AiScope,
    pub(super) call: AiToolCallRecord,
    pub(super) safe_failure: Option<AiApplicationToolFailureCode>,
}

impl OrmAiToolCallResultPreviewService {
    pub(super) async fn admit_preview(
        &self,
        principal: &AuthPrincipal,
        input: AiToolCallResultPreviewInput,
    ) -> Result<Option<AdmittedToolCallPreview>, AiError> {
        if input.session_id.is_nil() || input.tool_call_id.is_nil() {
            return Err(AiError::InvalidInput(
                "invalid tool result preview identity".to_owned(),
            ));
        }
        let requested_reference = crate::principal_projection::request_admission_reference(
            self.principal_projection.as_deref(),
            principal,
        )?;
        let current = self
            .runtime
            .resolve_current_principal(&requested_reference)
            .await?;
        if current.reference() != &requested_reference {
            return Err(AiError::ReauthorizationFailed);
        }
        let session = AiSessionRecord::find_by_id(&self.database, &input.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let (principal_kind, subject) = principal_identity(current.principal());
        if session.deleted_at.is_some()
            || session.owner_principal_kind != principal_kind
            || session.owner_subject != subject
        {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(&session);
        if !self
            .runtime
            .access_policy()
            .can_access_session(
                current.principal(),
                AiSessionId(session.id),
                AiSessionAction::Read,
            )
            .await
            .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_scope(current.principal(), &scope, AiSessionAction::Read)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        let call = AiToolCallRecord::find_by_id(&self.database, &input.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let run = AiRunRecord::find_by_id(&self.database, &call.run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .filter(|run| run.session_id == session.id)
            .ok_or(AiError::NotFound)?;
        let successful =
            call.state == "completed" && call.authorization_code.as_deref() == Some("allowed");
        let safe_failure = call
            .authorization_code
            .as_deref()
            .and_then(application_tool_failure_code)
            .filter(|_| call.state == "execution_failed");
        if call.run_id != run.id
            || (!successful && safe_failure.is_none())
            || call.completed_at.is_none()
            || call.payload_purged_at.is_some()
            || call.protected_result.is_none()
            || call.protected_arguments.is_none()
        {
            return Ok(None);
        }
        Ok(Some(AdmittedToolCallPreview {
            requested_reference,
            current,
            session_id: session.id,
            run_id: run.id,
            scope,
            call,
            safe_failure,
        }))
    }
}
