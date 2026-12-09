use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use super::service::AiAttachmentService;
use super::types::{
    AiAttachmentConnection, AiAttachmentUploadTicket, AiAttachmentView,
    CreateAiAttachmentUploadInput,
};
use crate::{AiError, AiSessionId};

/// Composable attachment query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiAttachmentQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiAttachmentQueryRoot {
    /// Lists bounded metadata for one visible owned session.
    async fn ai_attachments(
        &self,
        context: &Context<'_>,
        session_id: Uuid,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiAttachmentConnection> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let page = page.validate(50, 200).map_err(|error| (&error).extend())?;
        attachment_service(context)?
            .attachments(&principal, AiSessionId(session_id), page)
            .await
            .map_err(extend)
    }
}

/// Composable attachment mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiAttachmentMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiAttachmentMutationRoot {
    /// Creates an expiring one-time upload ticket.
    async fn create_ai_attachment_upload(
        &self,
        context: &Context<'_>,
        input: CreateAiAttachmentUploadInput,
    ) -> async_graphql::Result<AiAttachmentUploadTicket> {
        let principal = agql_auth::principal_from_ctx(context)?;
        attachment_service(context)?
            .create_upload(&principal, input)
            .await
            .map_err(extend)
    }

    /// Releases a clean ready upload for message linkage.
    async fn finalize_ai_attachment_upload(
        &self,
        context: &Context<'_>,
        attachment_id: Uuid,
    ) -> async_graphql::Result<AiAttachmentView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        attachment_service(context)?
            .finalize_upload(&principal, attachment_id)
            .await
            .map_err(extend)
    }

    /// Deletes one unlinked upload and its object.
    async fn remove_ai_attachment(
        &self,
        context: &Context<'_>,
        attachment_id: Uuid,
    ) -> async_graphql::Result<bool> {
        let principal = agql_auth::principal_from_ctx(context)?;
        attachment_service(context)?
            .remove_attachment(&principal, attachment_id)
            .await
            .map_err(extend)
    }
}

fn attachment_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiAttachmentService>> {
    context
        .data::<Arc<dyn AiAttachmentService>>()
        .cloned()
        .map_err(|_| {
            AiError::InvalidConfiguration("AI attachment service is not installed".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
