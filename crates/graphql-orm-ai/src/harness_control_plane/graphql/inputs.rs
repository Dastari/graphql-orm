use async_graphql::InputObject;

use crate::AiScopeInput;

use super::super::AiHarnessUsageAccess;

/// Input for updating a harness instance's usage-access consent state.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiHarnessUsageAccessInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Explicit consent state (`UNSET`, `ALLOWED`, or `DENIED`).
    pub usage_access: AiHarnessUsageAccess,
}

/// Input for triggering a host-reviewed harness self-update.
///
/// Intentionally carries no command, executable, version, or argument fields:
/// update execution is governed exclusively by the host's reviewed argv table
/// for verified install origins.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct ApplyAiHarnessUpdateInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
}

/// Input for starting a redacted interactive harness authentication flow.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct StartAiHarnessAuthFlowInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
}

/// Input for completing a browser auth interaction via a write-only callback.
///
/// Deliberately derives neither `Debug` nor `Clone` so secret callback
/// payloads cannot be accidentally logged or copied.
///
/// Note on tracing: `#[graphql(secret)]` redacts this input in
/// `async-graphql`'s `Logger` and `Tracing` extensions, but upstream
/// `async_graphql::extensions::OpenTelemetry` records raw `graphql.variables`
/// and `graphql.source` on spans at span start. Hosts must not enable that
/// extension on schemas composing this root, or must scrub those attributes
/// before export.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCallbackInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Server-minted auth flow identifier.
    pub flow_id: String,
    /// Write-only callback URL or authorization code (marked secret for
    /// GraphQL logging extensions, immediately wrapped in `SecretString`, and
    /// never echoed or stored in the ORM database).
    #[graphql(secret)]
    pub callback_payload: String,
}

/// One write-only credential field submission inside
/// [`SubmitAiHarnessAuthCredentialsInput`].
///
/// Deliberately derives neither `Debug` nor `Clone` so secret values cannot be
/// accidentally logged or copied.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCredentialFieldInput {
    /// Field identifier matching the active prompt's descriptor.
    pub field_id: String,
    /// Write-only field value (marked secret for GraphQL logging extensions
    /// and immediately wrapped in `SecretString`).
    #[graphql(secret)]
    pub value: String,
}

/// Input for submitting write-only credentials to an active harness auth flow.
///
/// Deliberately derives neither `Debug` nor `Clone`.
///
/// Note on tracing: `#[graphql(secret)]` redacts `entries` and `value` in
/// `async-graphql`'s `Logger` and `Tracing` extensions, but upstream
/// `async_graphql::extensions::OpenTelemetry` records raw `graphql.variables`
/// and `graphql.source` on spans at span start. Hosts must not enable that
/// extension on schemas composing this root, or must scrub those attributes
/// before export.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SubmitAiHarnessAuthCredentialsInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Server-minted auth flow identifier.
    pub flow_id: String,
    /// Bounded non-empty list of write-only credential fields.
    ///
    /// Marked `#[graphql(secret)]` in addition to the nested `value` field
    /// because `async-graphql`'s `stringify_execute_doc` does not descend into
    /// list-of-input-object elements when redacting secrets.
    #[graphql(secret)]
    pub entries: Vec<SubmitAiHarnessAuthCredentialFieldInput>,
}

/// Input for cancelling an active harness authentication flow.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct CancelAiHarnessAuthFlowInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
    /// Optional server-minted flow identifier to cancel.
    pub flow_id: Option<String>,
}

/// Input for signing out a harness instance and clearing external credentials.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SignOutAiHarnessAccountInput {
    /// Exact application scope.
    pub scope: AiScopeInput,
    /// Target harness instance identifier.
    pub instance_id: String,
}
