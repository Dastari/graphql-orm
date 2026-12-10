//! Provider-neutral AI harness control-plane contracts, traits, and GraphQL roots.
//!
//! This module implements Phase 1 of ADR-0016 as a strictly additive,
//! host-owned opt-in surface with no ORM persistence or
//! [`crate::AI_SCHEMA_MODULE_VERSION`] changes:
//!
//! - Driver identity ([`AiHarnessDriverKind`]) separated from per-account
//!   instance identity ([`AiHarnessInstanceId`]) and explicit per-instance
//!   usage-access consent ([`AiHarnessUsageAccess`]);
//! - Informational harness discovery ([`AiHarnessDiscoveryService`]);
//! - Typed model and option catalogs ([`AiHarnessModelCatalogService`],
//!   [`AiProviderOptionDescriptor`]);
//! - Maintenance/update advisories and admin-gated reviewed updates
//!   ([`AiHarnessMaintenanceService`], [`AiHarnessUpdateArgvPlan`]);
//! - Redacted account status and interactive login flows with strictly
//!   external credential custody ([`AiHarnessAccountService`]);
//! - Lightweight quota/plan-limit snapshots, deterministic sparse updates,
//!   transient-failure retention, and multi-instance pooling
//!   ([`AiHarnessQuotaService`], [`apply_quota_update`],
//!   [`resolve_quota_after_probe`], [`pool_harness_quotas`]);
//! - Composable GraphQL roots ([`AiHarnessQueryRoot`],
//!   [`AiHarnessMutationRoot`]) registered as AI control-plane roots so
//!   model-invoked tools cannot reach them.
//!
//! # Security boundaries
//!
//! - Discovery and catalog metadata are informational only and grant no
//!   execution, egress, approval, or tool authority.
//! - Raw OAuth tokens, refresh tokens, API keys, session cookies, and OAuth
//!   callback codes are never persisted in the ORM database or returned by any
//!   control-plane view.
//! - Interactive browser URLs allow `https://` and loopback-only `http://`
//!   (`127.0.0.1`, `[::1]`, `localhost`) with no userinfo; device-code
//!   verification URLs require `https://`.
//! - Self-update execution accepts no user-supplied command or arguments,
//!   binds `Npm`/`Mise` plans to their exact updater basenames, rejects shell
//!   interpreters and common launchers/interpreters, and requires verified
//!   post-update version and binary SHA-256 evidence.
//! - [`AiHarnessQueryRoot`] and [`AiHarnessMutationRoot`] enforce
//!   [`AiHarnessControlPlaneAccessPolicy`] from the GraphQL schema context and
//!   fail closed when absent or denied. List and pooled queries
//!   (`aiHarnesses`, `aiHarnessQuotas`, `aiHarnessPooledQuota`) authorize
//!   scope-level listing with `instance_id == None` first, then filter every
//!   returned instance with `Some(&instance_id)` and drop denied rows before
//!   validation or pooling.
//! - Live sign-in material (`Browser` URLs, `DeviceCode` user codes,
//!   `Credentials` prompts, and `Terminal` excerpts) is projected only to
//!   principals authorized for
//!   [`AiHarnessControlPlaneAction::ManageAccountAuth`]. Drivers must never
//!   place URLs, device user codes, prompts, or terminal output in
//!   [`AiHarnessAuthFlowState::status_message`].
//! - Secret-bearing GraphQL inputs (`callbackPayload`, credential `entries`
//!   and `value`) are marked `#[graphql(secret)]` so `async-graphql`'s
//!   `Logger` and `Tracing` extensions redact them. Upstream
//!   `async_graphql::extensions::OpenTelemetry`, however, records raw
//!   `graphql.variables` and `graphql.source` attributes at span start, so
//!   hosts must not enable that extension on schemas composing these roots or
//!   must scrub those span attributes before export.

mod access_policy;
mod account;
mod catalog;
mod discovery;
mod graphql;
mod identity;
mod limits;
mod locking;
mod maintenance;
mod quota;
mod urls;
mod validation;

pub use access_policy::{
    AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction,
    DenyAllAiHarnessControlPlaneAccessPolicy, authorize_harness_control_plane_action,
};
pub use account::{
    AiHarnessAccountService, AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowState, AiHarnessAuthFlowStateView,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessAuthInteractionKind,
    AiHarnessAuthInteractionView, AiHarnessCredentialFieldDescriptor, AiHarnessCredentialFieldKind,
    AiHarnessCredentialOwner,
};
pub use catalog::{
    AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry, AiHarnessModelCatalogEntryView,
    AiHarnessModelCatalogService, AiProviderOptionChoice, AiProviderOptionDescriptor,
    AiProviderOptionDescriptorView, AiProviderOptionKind, AiProviderOptionRole,
};
pub use discovery::{
    AiHarnessCapabilitiesView, AiHarnessDiscoveryService, AiHarnessReadiness,
    AiInstalledHarnessView,
};
pub use graphql::{
    AiHarnessMutationRoot, AiHarnessQueryRoot, ApplyAiHarnessUpdateInput,
    CancelAiHarnessAuthFlowInput, SetAiHarnessUsageAccessInput, SignOutAiHarnessAccountInput,
    StartAiHarnessAuthFlowInput, SubmitAiHarnessAuthCallbackInput,
    SubmitAiHarnessAuthCredentialFieldInput, SubmitAiHarnessAuthCredentialsInput,
};
pub use identity::{AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessUsageAccess};
pub use limits::{
    MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES, MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS,
    MAX_AI_HARNESS_COMMAND_BYTES, MAX_AI_HARNESS_CREDENTIAL_FIELDS, MAX_AI_HARNESS_DISPLAY_BYTES,
    MAX_AI_HARNESS_DRIVER_KIND_BYTES, MAX_AI_HARNESS_IDENTIFIER_BYTES, MAX_AI_HARNESS_INSTANCES,
    MAX_AI_HARNESS_MODEL_OPTIONS, MAX_AI_HARNESS_MODELS, MAX_AI_HARNESS_OPTION_CHOICES,
    MAX_AI_HARNESS_QUOTA_MODEL_IDS, MAX_AI_HARNESS_QUOTA_WINDOWS,
    MAX_AI_HARNESS_SECRET_INPUT_BYTES, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES,
    MAX_AI_HARNESS_UPDATE_ARGV, MAX_AI_HARNESS_URL_BYTES,
};
pub use locking::{AiHarnessInstanceLockGuard, AiHarnessInstanceLockRegistry};
pub use maintenance::{
    AiHarnessInstallOrigin, AiHarnessMaintenanceService, AiHarnessUpdateAdvisory,
    AiHarnessUpdateArgvPlan, AiHarnessUpdateOutcome,
};
pub use quota::{
    AiHarnessPooledQuotaView, AiHarnessPooledQuotaWindowView, AiHarnessQuotaService,
    AiHarnessQuotaSnapshot, AiHarnessQuotaUpdate, AiPooledQuotaInstanceWindowView, AiQuotaPatch,
    AiQuotaResetCreditsView, AiQuotaUnavailableReason, AiQuotaWindow, AiQuotaWindowKind,
    apply_quota_update, pool_harness_quotas, resolve_quota_after_probe,
};
pub use urls::{AiHarnessAuthUrl, AiHarnessHttpsUrl};
pub(crate) use validation::{
    validate_display_text, validate_driver_kind, validate_identifier, validate_instance_id,
    validate_optional_display_text, validate_timestamp,
};
