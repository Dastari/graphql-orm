//! `AiAttachmentService` trait routing for [`OrmAiAttachmentService`].

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::super::service::OrmAiAttachmentService;
use crate::{
    AiAttachmentConnection, AiAttachmentService, AiAttachmentUploadTicket, AiAttachmentView,
    AiError, AiSessionId, CreateAiAttachmentUploadInput,
};

#[async_trait]
impl AiAttachmentService for OrmAiAttachmentService {
    async fn attachments(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiAttachmentConnection, AiError> {
        self.list_attachments(principal, session_id, page).await
    }

    async fn create_upload(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiAttachmentUploadInput,
    ) -> Result<AiAttachmentUploadTicket, AiError> {
        self.create_upload_ticket(principal, input).await
    }

    async fn finalize_upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
    ) -> Result<AiAttachmentView, AiError> {
        self.finalize_attachment_upload(principal, attachment_id)
            .await
    }

    async fn remove_attachment(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
    ) -> Result<bool, AiError> {
        self.remove_attachment_record(principal, attachment_id)
            .await
    }
}
