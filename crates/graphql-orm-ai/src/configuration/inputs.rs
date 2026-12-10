use async_graphql::{Enum, InputObject};
#[cfg(doc)]
use secrecy::SecretString;
use uuid::Uuid;

use super::endpoints::AiProviderKindInput;
use crate::{AiContentProtectionMode, AiScopeInput};

/// Stable budget reset interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiBudgetIntervalInput {
    /// Fixed UTC-aligned minute.
    Minute,
    /// Fixed UTC-aligned hour.
    Hour,
    /// Fixed UTC-aligned day.
    Day,
    /// UTC calendar month.
    Month,
    /// Never resets automatically.
    Lifetime,
}

impl AiBudgetIntervalInput {
    /// Stable persistence value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minute => "minute",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Month => "month",
            Self::Lifetime => "lifetime",
        }
    }
}

/// Exact one-shot privileged reclamation of one stranded reservation.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct ReclaimAiBudgetReservationInput {
    /// Exact scope the reservation must belong to.
    pub scope: AiScopeInput,
    /// Reservation to resolve.
    pub reservation_id: Uuid,
    /// Expected reservation CAS version.
    pub expected_version: i64,
}

/// Provider profile CAS upsert.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UpsertAiProviderProfileInput {
    /// Existing profile ID, or absent to create.
    pub id: Option<Uuid>,
    /// Owning scope.
    pub scope: AiScopeInput,
    /// Provider family.
    pub provider_kind: AiProviderKindInput,
    /// Administrative display name.
    pub display_name: String,
    /// Endpoint for explicitly configurable providers. Ollama requires an
    /// origin with a root path. OpenAI-compatible and Chat Completions
    /// require a non-root path of at most 2048 bytes.
    pub base_url: Option<String>,
    /// Required reviewed contract only for `OpenAiCompatible` profiles.
    pub openai_compatible: Option<AiOpenAiCompatibleProfileInput>,
    /// Enable routing after all other policy gates pass.
    pub enabled: bool,
    /// Expected CAS version for an update.
    pub expected_version: Option<i64>,
}

/// Reviewed GraphQL configuration for an OpenAI-compatible profile.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiOpenAiCompatibleProfileInput {
    /// Exact provider retention label used by egress policy.
    pub retention: String,
    /// Permit strict custom application tools.
    pub custom_tools: bool,
    /// Permit parallel custom tool calls.
    pub parallel_tool_calls: bool,
    /// Permit JSON-schema structured output.
    pub structured_output: bool,
    /// Permit provider-retained response-ID continuation.
    pub provider_retained_continuation: bool,
}

/// Credential rotation input. This type deliberately does not derive `Debug`,
/// `Clone`, serialization, or equality.
#[derive(InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiProviderCredentialInput {
    /// Provider profile.
    pub profile_id: Uuid,
    /// Provider credential plaintext. It is converted to [`SecretString`]
    /// immediately in the resolver and must never be persisted in this form.
    ///
    /// Marked `#[graphql(secret)]` so `async-graphql`'s `Logger` and `Tracing`
    /// extensions redact it. Upstream `async_graphql::extensions::OpenTelemetry`
    /// still records raw `graphql.variables` and `graphql.source` in spans at
    /// span start; hosts must not enable that extension on schemas composing
    /// this root or must scrub those attributes before export.
    #[graphql(secret)]
    pub credential: String,
    /// Expected provider-profile CAS version.
    pub expected_version: i64,
}

/// Credential removal input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct RemoveAiProviderCredentialInput {
    /// Provider profile.
    pub profile_id: Uuid,
    /// Expected provider-profile CAS version.
    pub expected_version: i64,
}

/// Content-protection policy CAS input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiContentProtectionPolicyInput {
    /// Owning scope.
    pub scope: AiScopeInput,
    /// Database-managed or application-level envelope encryption.
    pub mode: AiContentProtectionModeInput,
    /// Non-secret key-policy reference for application encryption.
    pub key_policy_reference: Option<String>,
    /// Expected CAS version, or absent to create.
    pub expected_version: Option<i64>,
}

/// Scope retention-policy CAS input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SetAiRetentionPolicyInput {
    /// Owning scope.
    pub scope: AiScopeInput,
    /// Optional message retention in seconds.
    pub message_retention_seconds: Option<i64>,
    /// Live-delta retention in seconds.
    pub delta_retention_seconds: i64,
    /// Raw provider/tool payload retention in seconds.
    pub raw_payload_retention_seconds: i64,
    /// Audit-fact retention in seconds.
    pub audit_retention_seconds: i64,
    /// Delay before deleted content may be physically purged, in seconds.
    pub deleted_content_purge_seconds: i64,
    /// Require provider-persistent file deletion during purge.
    pub provider_file_delete_required: bool,
    /// Cross-session inbox-event retention in seconds.
    pub inbox_event_retention_seconds: i64,
    /// Most recent cross-session inbox events retained regardless of age.
    pub inbox_minimum_events: i64,
    /// Expected CAS version, or absent to create.
    pub expected_version: Option<i64>,
}

/// Budget-policy CAS create/update input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct UpsertAiBudgetPolicyInput {
    /// Existing policy ID, or absent to create.
    pub id: Option<Uuid>,
    /// Exact owning scope. On update this immutable binding must match.
    pub scope: AiScopeInput,
    /// Optional exact principal kind. Kind and subject must be supplied or
    /// omitted together and are immutable after creation.
    pub principal_kind: Option<String>,
    /// Optional exact principal subject.
    pub principal_subject: Option<String>,
    /// Reset interval, immutable after creation.
    pub interval: AiBudgetIntervalInput,
    /// Optional total input-token ceiling.
    pub maximum_input_tokens: Option<i64>,
    /// Optional output-token ceiling.
    pub maximum_output_tokens: Option<i64>,
    /// Optional tool-unit ceiling.
    pub maximum_tool_units: Option<i64>,
    /// Optional image-unit ceiling.
    pub maximum_image_units: Option<i64>,
    /// Optional deployment-defined cost ceiling in microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Optional provider run/call ceiling.
    pub maximum_runs: Option<i64>,
    /// Whether this policy participates in new reservations.
    pub enabled: bool,
    /// Expected CAS version for an update; absent on create.
    pub expected_version: Option<i64>,
}

/// GraphQL content-protection mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiContentProtectionModeInput {
    /// Deployment database/storage encryption at rest.
    DatabaseManaged,
    /// Application-level authenticated encryption before ORM persistence.
    ApplicationEncrypted,
}

impl From<AiContentProtectionModeInput> for AiContentProtectionMode {
    fn from(value: AiContentProtectionModeInput) -> Self {
        match value {
            AiContentProtectionModeInput::DatabaseManaged => Self::DatabaseManaged,
            AiContentProtectionModeInput::ApplicationEncrypted => Self::ApplicationEncrypted,
        }
    }
}
