//! Message input validation, session write/execution authorization, and principal admission.

use agql_auth::AuthPrincipal;
use uuid::Uuid;

use super::super::service::OrmAiSessionService;
use crate::orm_support::record_scope;
use crate::{AiError, AiScope, AiSessionAction, AiSessionId, SendAiMessageInput};

pub(super) struct AdmittedMessageSession {
    pub(super) deduplicated_attachments: Vec<Uuid>,
    pub(super) scope: AiScope,
    pub(super) execution_selection: Option<String>,
}

impl OrmAiSessionService {
    pub(super) async fn validate_and_admit_message_session(
        &self,
        principal: &AuthPrincipal,
        input: &SendAiMessageInput,
    ) -> Result<AdmittedMessageSession, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if input.text.trim().is_empty()
            || input.text.len() > self.limits.maximum_message_bytes
            || input.attachment_ids.len() > self.limits.maximum_attachments
        {
            return Err(AiError::InvalidInput(
                "message exceeds configured limits".to_owned(),
            ));
        }
        let mut deduplicated_attachments = input.attachment_ids.clone();
        deduplicated_attachments.sort_unstable();
        deduplicated_attachments.dedup();
        if deduplicated_attachments.len() != input.attachment_ids.len() {
            return Err(AiError::InvalidInput("duplicate attachment ID".to_owned()));
        }
        match &self.entity_references {
            Some(registry) => registry.validate(&input.references)?,
            None if input.references.is_empty() => {}
            None => {
                return Err(AiError::InvalidInput(
                    "entity references are not enabled".to_owned(),
                ));
            }
        }
        self.require_session_policy(
            principal,
            AiSessionId(input.session_id),
            AiSessionAction::Write,
        )
        .await?;
        let session = self
            .visible_session(
                principal,
                AiSessionId(input.session_id),
                AiSessionAction::Write,
            )
            .await?
            .ok_or(AiError::NotFound)?;
        if session.state != "active" {
            return Err(AiError::Conflict);
        }
        let scope = record_scope(&session);
        let execution_selection = session.execution_selection.clone();
        match (
            &self.execution_selection_resolver,
            execution_selection.as_deref(),
        ) {
            (Some(selection_policy_resolver), Some(encoded)) => {
                let selection = crate::AiSessionExecutionSelection::decode(encoded)?;
                if selection_policy_resolver
                    .resolve(principal, &scope, Some(&selection.as_input()))
                    .await?
                    != selection
                {
                    return Err(AiError::SessionExecutionUnavailable);
                }
            }
            (Some(_), None) => return Err(AiError::SessionExecutionUnbound),
            (None, Some(_)) => return Err(AiError::SessionExecutionUnavailable),
            (None, None) => {}
        }

        Ok(AdmittedMessageSession {
            deduplicated_attachments,
            scope,
            execution_selection,
        })
    }

    pub(super) async fn admit_message_principal_reference(
        &self,
        principal: &AuthPrincipal,
        session_id: Uuid,
        run_id: Uuid,
    ) -> Result<serde_json::Value, AiError> {
        let admitted = crate::principal_projection::request_admission_reference(
            self.principal_projection.as_deref(),
            principal,
        )?;
        let reference = match &self.run_authorization {
            Some(authorization) => {
                authorization
                    .issue(principal, &admitted, session_id, run_id)
                    .await?
            }
            None => admitted,
        };
        if let Some(admission) = &self.submission_admission {
            admission.admit(&reference).await?;
        }
        serde_json::to_value(reference).map_err(|_| AiError::PersistenceFailed)
    }
}
