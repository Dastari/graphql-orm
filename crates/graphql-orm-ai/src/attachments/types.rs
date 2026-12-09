use std::fmt;

use async_graphql::{InputObject, Object, SimpleObject};
use graphql_orm::graphql::pagination::PageInfo;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

/// Bounded client-visible attachment metadata.
///
/// Storage keys, upload-token hashes, scanner details, and provider file
/// references are deliberately absent.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiAttachmentView {
    /// AI-owned opaque attachment identifier.
    pub id: Uuid,
    /// Owning session.
    pub session_id: Uuid,
    /// Message linked after ordinary message creation, when present.
    pub message_id: Option<Uuid>,
    /// Sanitized display filename; never a storage path.
    pub safe_filename: String,
    /// Caller-declared MIME metadata, when supplied.
    pub declared_mime: Option<String>,
    /// Scanner-detected MIME, when scanning completed.
    pub detected_mime: Option<String>,
    /// Expected upload bytes bound into the ticket.
    pub expected_byte_count: Option<i64>,
    /// Verified stored bytes, when upload completed.
    pub byte_count: Option<i64>,
    /// Pending/uploading/ready/released/rejected/deleting/deleted state.
    pub quarantine_state: String,
    /// Pending/clean/rejected/failed state.
    pub scan_state: String,
    /// Stable redacted rejection code, when rejected.
    pub rejection_code: Option<String>,
    /// Creation time in Unix seconds.
    pub created_at: i64,
    /// Release time in Unix seconds.
    pub finalized_at: Option<i64>,
}

/// One attachment connection edge.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiAttachmentEdge {
    /// Attachment metadata.
    pub node: AiAttachmentView,
    /// Opaque keyset cursor.
    pub cursor: String,
}

/// Bounded attachment connection.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiAttachmentConnection {
    /// Bounded edges.
    pub edges: Vec<AiAttachmentEdge>,
    /// Relay page metadata.
    pub page_info: PageInfo,
}

/// Creates one exact pending upload.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct CreateAiAttachmentUploadInput {
    /// Active owning session.
    pub session_id: Uuid,
    /// User-supplied display filename. It is sanitized and never used as a key.
    pub filename: String,
    /// Optional declared MIME metadata. Content scanning remains authoritative.
    pub declared_mime: Option<String>,
    /// Exact expected byte count, bounded by deployment policy.
    pub expected_byte_count: i64,
}

/// One-time upload capability returned only by creation.
///
/// The token is intentionally available to the GraphQL response and upload
/// handler, but is redacted from `Debug`, is not serializable, and is never
/// persisted in plaintext. Possession alone is insufficient: the streaming
/// upload boundary also requires the current authenticated owner.
#[derive(Clone)]
pub struct AiAttachmentUploadTicket {
    attachment: AiAttachmentView,
    token: SecretString,
    expires_at: i64,
}

impl AiAttachmentUploadTicket {
    pub(crate) fn new(attachment: AiAttachmentView, token: SecretString, expires_at: i64) -> Self {
        Self {
            attachment,
            token,
            expires_at,
        }
    }

    /// Pending attachment metadata.
    pub const fn attachment(&self) -> &AiAttachmentView {
        &self.attachment
    }

    /// One-time upload secret for a trusted streaming handler.
    ///
    /// Callers must not log, persist, reuse, or place this value in a URL.
    pub const fn secret(&self) -> &SecretString {
        &self.token
    }

    /// Ticket expiry in Unix seconds.
    pub const fn expires_at(&self) -> i64 {
        self.expires_at
    }
}

impl fmt::Debug for AiAttachmentUploadTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiAttachmentUploadTicket")
            .field("attachment", &self.attachment)
            .field("token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiAttachmentUploadTicket {
    /// Pending attachment metadata.
    async fn attachment_metadata(&self) -> &AiAttachmentView {
        &self.attachment
    }

    /// One-time upload secret. Clients must send it in a protected request
    /// header to the host-owned streaming endpoint and then discard it.
    async fn upload_token(&self) -> String {
        self.token.expose_secret().to_owned()
    }

    /// Ticket expiry in Unix seconds.
    async fn upload_expires_at(&self) -> i64 {
        self.expires_at
    }
}
