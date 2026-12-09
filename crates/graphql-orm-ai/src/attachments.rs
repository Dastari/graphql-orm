//! Owner-isolated attachment intake, scanning, and GraphQL contracts.

mod cleanup;
mod provider;
mod roots;
mod scanning;
mod service;
mod types;
mod validation;

pub use cleanup::{
    AiAttachmentCleanupReport, AiAttachmentCleanupService, AiProviderFileDeletionRequest,
    AiProviderFileDeletionService,
};
pub use provider::{
    AiProviderAttachmentRequest, AiProviderAttachmentResolver, AiResolvedProviderAttachment,
};
pub use roots::{AiAttachmentMutationRoot, AiAttachmentQueryRoot};
pub use scanning::{
    AiAttachmentAcceptancePolicy, AiAttachmentCandidate, AiAttachmentScanReport,
    AiAttachmentScanRequest, AiAttachmentScanVerdict, AiAttachmentScanner,
    DenyAllAiAttachmentAcceptancePolicy,
};
pub use service::{AiAttachmentService, AiAttachmentUploadService};
pub use types::{
    AiAttachmentConnection, AiAttachmentEdge, AiAttachmentUploadTicket, AiAttachmentView,
    CreateAiAttachmentUploadInput,
};
pub(crate) use validation::{valid_mime, valid_safe_reference};
