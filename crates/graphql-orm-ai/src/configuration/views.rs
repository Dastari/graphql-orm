use async_graphql::SimpleObject;
use uuid::Uuid;

/// Redacted provider profile. Credential references and values are omitted.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiProviderProfileView {
    /// Profile ID.
    pub id: Uuid,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Stable provider kind.
    pub provider_kind: String,
    /// Administrative display name.
    pub display_name: String,
    /// Reviewed endpoint; native providers omit it. This is administrative
    /// configuration and must not be exposed to untrusted model input.
    pub base_url: Option<String>,
    /// Reviewed OpenAI-compatible capability/retention profile when configured.
    pub openai_compatible: Option<AiOpenAiCompatibleProfileView>,
    /// Whether a credential reference is configured.
    pub credential_configured: bool,
    /// Whether routing may select this profile.
    pub enabled: bool,
    /// CAS version.
    pub row_version: i64,
    /// Update time in Unix seconds.
    pub updated_at: i64,
}

/// Redacted reviewed contract for an OpenAI-compatible provider profile.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiOpenAiCompatibleProfileView {
    /// Exact retention label required in every egress manifest.
    pub retention: String,
    /// Whether strict custom application tools are supported.
    pub custom_tools: bool,
    /// Whether parallel custom tool calls are supported.
    pub parallel_tool_calls: bool,
    /// Whether JSON-schema structured output is supported.
    pub structured_output: bool,
    /// Whether provider-retained response-ID continuation is supported.
    pub provider_retained_continuation: bool,
}

/// Redacted scope content-protection state.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiContentProtectionPolicyView {
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Stable selected mode.
    pub protection_mode: String,
    /// Whether migration/re-protection is ready.
    pub ready: bool,
    /// CAS version.
    pub row_version: i64,
    /// Effective time in Unix seconds.
    pub effective_at: i64,
}

/// Redacted retention and purge settings for one application scope.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiRetentionPolicyView {
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Optional tenant boundary.
    pub tenant_id: Option<String>,
    /// Optional message retention in seconds; absent means no automatic
    /// message-age purge is configured.
    pub message_retention_seconds: Option<i64>,
    /// Live-delta retention in seconds.
    pub delta_retention_seconds: i64,
    /// Raw provider/tool payload retention in seconds.
    pub raw_payload_retention_seconds: i64,
    /// Audit-fact retention in seconds.
    pub audit_retention_seconds: i64,
    /// Delay before deleted content may be physically purged, in seconds.
    pub deleted_content_purge_seconds: i64,
    /// Whether provider-persistent files must be deleted during purge.
    pub provider_file_delete_required: bool,
    /// Cross-session inbox-event retention in seconds.
    pub inbox_event_retention_seconds: i64,
    /// Most recent cross-session inbox events retained regardless of age.
    pub inbox_minimum_events: i64,
    /// CAS version.
    pub row_version: i64,
    /// Update time in Unix seconds.
    pub updated_at: i64,
}

/// Redacted scope/principal budget ceiling.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetPolicyView {
    /// Policy ID.
    pub id: Uuid,
    /// Exact scope kind.
    pub scope_kind: String,
    /// Exact scope ID.
    pub scope_id: String,
    /// Optional tenant boundary. Absence is a tenant wildcard for matching
    /// scope kind/ID and requires host authorization to manage.
    pub tenant_id: Option<String>,
    /// Optional exact principal kind; present only with principal subject.
    pub principal_kind: Option<String>,
    /// Optional exact principal subject; present only with principal kind.
    pub principal_subject: Option<String>,
    /// Stable reset interval.
    pub interval_kind: String,
    /// Maximum total input tokens.
    pub maximum_input_tokens: Option<i64>,
    /// Maximum output tokens.
    pub maximum_output_tokens: Option<i64>,
    /// Maximum tool units.
    pub maximum_tool_units: Option<i64>,
    /// Maximum image units.
    pub maximum_image_units: Option<i64>,
    /// Maximum deployment-defined cost microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Maximum provider runs/calls.
    pub maximum_runs: Option<i64>,
    /// Whether this policy participates in new reservations.
    pub enabled: bool,
    /// CAS version.
    pub row_version: i64,
    /// Update time in Unix seconds.
    pub updated_at: i64,
}

/// Observable capacity of one budget policy for its current period.
///
/// Reserved and committed amounts are both counted against the policy ceiling.
/// Reserved capacity that never reconciles is therefore indistinguishable from
/// spend, which is why the stranded-reservation counts below sit beside it.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetPolicyCapacityView {
    /// Policy ID.
    pub policy_id: Uuid,
    /// Stable reset interval.
    pub interval_kind: String,
    /// Whether the policy participates in new reservations.
    pub enabled: bool,
    /// Deterministic key of the period these amounts describe, absent when no
    /// counter row exists yet for the current period.
    pub period_key: Option<String>,
    /// Period start in Unix seconds, absent with `period_key`.
    pub period_started_at: Option<i64>,
    /// Period end in Unix seconds, absent with `period_key`.
    pub period_ends_at: Option<i64>,
    /// Input tokens currently held by unreconciled reservations.
    pub reserved_input_tokens: i64,
    /// Output tokens currently held by unreconciled reservations.
    pub reserved_output_tokens: i64,
    /// Tool units currently held by unreconciled reservations.
    pub reserved_tool_units: i64,
    /// Image units currently held by unreconciled reservations.
    pub reserved_image_units: i64,
    /// Cost microunits currently held by unreconciled reservations.
    pub reserved_cost_microunits: i64,
    /// Runs currently held by unreconciled reservations.
    pub reserved_runs: i64,
    /// Committed input tokens for the period.
    pub committed_input_tokens: i64,
    /// Committed output tokens for the period.
    pub committed_output_tokens: i64,
    /// Committed tool units for the period.
    pub committed_tool_units: i64,
    /// Committed image units for the period.
    pub committed_image_units: i64,
    /// Committed cost microunits for the period.
    pub committed_cost_microunits: i64,
    /// Committed runs for the period.
    pub committed_runs: i64,
    /// Configured input-token ceiling.
    pub maximum_input_tokens: Option<i64>,
    /// Configured output-token ceiling.
    pub maximum_output_tokens: Option<i64>,
    /// Configured tool-unit ceiling.
    pub maximum_tool_units: Option<i64>,
    /// Configured image-unit ceiling.
    pub maximum_image_units: Option<i64>,
    /// Configured cost ceiling in microunits.
    pub maximum_cost_microunits: Option<i64>,
    /// Configured run ceiling.
    pub maximum_runs: Option<i64>,
}

/// One unreconciled budget reservation visible to budget administration.
///
/// It carries capacity accounting and durable run linkage only: never a
/// prompt, transcript, provider payload, principal identity, or credential.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetReservationCapacityView {
    /// Reservation ID.
    pub id: Uuid,
    /// Owning run.
    pub run_id: Uuid,
    /// Stable reservation state: `reserved`, `uncertain`, or `committed`
    /// after reclamation.
    pub state: String,
    /// Reservation expiry in Unix seconds.
    pub expires_at: i64,
    /// Creation time in Unix seconds.
    pub created_at: i64,
    /// Whether the reservation's expiry has passed.
    pub expired: bool,
    /// Whether the owning run reached a terminal state.
    pub run_terminal: bool,
    /// Whether the deployment is enabled and the durable time/run conditions
    /// make this reservation a reclamation candidate. The mutation separately
    /// rechecks current authorization, recent MFA, exact CAS, scope and stored
    /// graph integrity; this field grants no authority and does not predict
    /// those later checks.
    pub reclaimable: bool,
    /// Input tokens originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_input_tokens: i64,
    /// Output tokens originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_output_tokens: i64,
    /// Tool units originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_tool_units: i64,
    /// Image units originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_image_units: i64,
    /// Cost microunits originally reserved. These count as held capacity only
    /// while the reservation is unresolved.
    pub reserved_cost_microunits: i64,
    /// Runs originally reserved. These count as held capacity only while the
    /// reservation is unresolved.
    pub reserved_runs: i64,
    /// CAS version required to reclaim it.
    pub row_version: i64,
}

/// Bounded capacity and stranded-reservation report for one exact scope.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiBudgetScopeCapacityView {
    /// Current-period capacity for every policy bound to the exact scope.
    pub policies: Vec<AiBudgetPolicyCapacityView>,
    /// Reservations in state `uncertain` for the scope within the bounded
    /// read window.
    pub uncertain_reservation_count: i64,
    /// Reservations in state `reserved` for the scope within the bounded read
    /// window.
    pub reserved_reservation_count: i64,
    /// Unreconciled reservations whose expiry has already passed.
    pub expired_reservation_count: i64,
    /// Unreconciled reservations meeting the deployment and durable time/run
    /// candidate conditions. Mutation authorization and CAS are separate.
    pub reclaimable_reservation_count: i64,
    /// Oldest unreconciled reservations first, bounded by the read window.
    pub reservations: Vec<AiBudgetReservationCapacityView>,
    /// Whether the bounded read window was filled, making every count above a
    /// lower bound rather than an exact total.
    pub truncated: bool,
}
