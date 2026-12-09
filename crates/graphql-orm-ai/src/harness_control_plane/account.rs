//! Redacted harness account status and interactive login flow contracts.
//!
//! Raw OAuth tokens, refresh tokens, API keys, session cookies, and OAuth
//! callback codes are never persisted in the ORM database or returned by any
//! view in this module.

mod flow_state;
mod interaction;
mod service;
mod status;
mod submissions;

pub use flow_state::{AiHarnessAuthFlowState, AiHarnessAuthFlowStateView, AiHarnessAuthFlowStatus};
pub use interaction::{
    AiHarnessAuthInteraction, AiHarnessAuthInteractionKind, AiHarnessAuthInteractionView,
    AiHarnessCredentialFieldDescriptor, AiHarnessCredentialFieldKind,
};
pub use service::AiHarnessAccountService;
pub use status::{AiHarnessAccountStatusView, AiHarnessCredentialOwner};
pub use submissions::{AiHarnessAuthCallbackSubmission, AiHarnessAuthCredentialEntry};
