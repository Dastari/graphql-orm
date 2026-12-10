//! Composable authenticated GraphQL roots for the AI harness control plane.
//!
//! Every query and mutation resolver enforces
//! [`super::AiHarnessControlPlaneAccessPolicy`] from the GraphQL schema
//! context before invoking any host service, failing closed with
//! [`crate::AiError::Forbidden`] when no policy is installed or when access is
//! denied.

mod context;
mod inputs;
mod mutation_root;
mod query_root;
mod quota_validation;

pub use inputs::{
    ApplyAiHarnessUpdateInput, CancelAiHarnessAuthFlowInput, SetAiHarnessUsageAccessInput,
    SignOutAiHarnessAccountInput, StartAiHarnessAuthFlowInput, SubmitAiHarnessAuthCallbackInput,
    SubmitAiHarnessAuthCredentialFieldInput, SubmitAiHarnessAuthCredentialsInput,
};
pub use mutation_root::AiHarnessMutationRoot;
pub use query_root::AiHarnessQueryRoot;
