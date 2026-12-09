use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use graphql_orm_storage::StorageByteStream;
use secrecy::SecretString;
use uuid::Uuid;

use super::types::{
    AiAttachmentConnection, AiAttachmentUploadTicket, AiAttachmentView,
    CreateAiAttachmentUploadInput,
};
use crate::{AiError, AiSessionId};

/// Owner/scope-aware attachment GraphQL backend.
#[async_trait]
pub trait AiAttachmentService: Send + Sync {
    /// Lists a bounded session attachment window.
    ///
    /// # Errors
    ///
    /// Returns a safe authorization, validation, or persistence error.
    async fn attachments(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiAttachmentConnection, AiError>;

    /// Creates one expiring, one-use upload capability.
    ///
    /// # Errors
    ///
    /// Returns a safe authorization, validation, protection, or persistence
    /// error. The raw token is returned only on successful creation.
    async fn create_upload(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiAttachmentUploadInput,
    ) -> Result<AiAttachmentUploadTicket, AiError>;

    /// Releases one clean ready object for message linkage.
    ///
    /// # Errors
    ///
    /// Returns a safe authorization, state, protection, or persistence error.
    async fn finalize_upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
    ) -> Result<AiAttachmentView, AiError>;

    /// Removes one unlinked attachment and its stored object.
    ///
    /// # Errors
    ///
    /// Returns a safe authorization, state, storage, or persistence error.
    async fn remove_attachment(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
    ) -> Result<bool, AiError>;
}

/// Authenticated streaming upload boundary.
///
/// Large bytes do not pass through ordinary GraphQL JSON. Implementations must
/// require both the current authenticated owner and the exact one-time token.
#[async_trait]
pub trait AiAttachmentUploadService: Send + Sync {
    /// Stores, scans, and promotes one exact ticketed body into ready state.
    ///
    /// # Errors
    ///
    /// Returns a safe error for invalid/expired/used tokens, owner or scope
    /// denial, stream/size/hash mismatch, scan/policy rejection, storage
    /// failure, or persistence conflict. Failed work is never released.
    async fn upload(
        &self,
        principal: &AuthPrincipal,
        attachment_id: Uuid,
        token: SecretString,
        body: StorageByteStream,
    ) -> Result<AiAttachmentView, AiError>;
}
