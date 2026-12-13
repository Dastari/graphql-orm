//! Fenced, protected execution of explicitly registered application tools.

mod application_service;
mod approval_request;
mod approved_execution;
mod approved_prepare;
mod broker_disclosure;
mod broker_failure;
mod broker_metadata;
mod brokered;
mod call_context;
mod call_outcomes;
mod call_validation;
mod capability_broker;
mod consequential_service;
mod media;
mod native_approval;
mod native_preflight;
mod read_only;
mod task_context;
mod unapproved_execution;
mod unapproved_request;
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use brokered::{BROKERED_CALL_EVIDENCE_FORMAT, open_call_arguments};
pub(crate) use brokered::{
    BrokeredRuleFence, ResolvedApplicationCall, brokered_rules_admit, offered_broker_operation,
    protected_arguments_match, row_records_call, row_records_parts, valid_provider_identity,
};
pub(crate) use native_preflight::{
    NativePreflightRefusal, NativeToolClassification, native_preflight_failure_code,
};

use broker_disclosure::{
    broker_disclosure_fingerprint, brokered_static_descriptor, brokered_static_plan_schema,
    classification_value, client_deferred_discovery_disclosure_fingerprint,
    continuation_disclosure_fingerprint, risk_value, safe_failure_disclosure_fingerprint,
};
pub(crate) use broker_failure::BrokerCallFailure;
use broker_failure::DEFERRED_DISCOVERY_BYTES_CORRECTION;
pub(crate) use broker_metadata::BrokerMetadataRequest;
use broker_metadata::{BrokerCallOutput, broker_metadata_maximum_bytes};
pub use call_context::{
    AiApplicationToolCallContext, AiApplicationToolCallLimits, AiApplicationToolCallState,
    AiToolResultEgressRoute,
};
pub use call_outcomes::{
    AiApplicationToolDisposition, AiCanonicalActionPreviewBuilder, AiConsequentialToolCallOutcome,
    AiDurableApplicationToolOutcome, AiPersistedApplicationToolCall,
    AiRequestedConsequentialToolCall,
};
use call_validation::{
    build_approval_binding, build_tool_request, protection_context, valid_audit_reference,
    validate_approval_descriptor, validate_provider_binding, validate_session_binding,
    validate_supervised_descriptor,
};
pub(crate) use call_validation::{canonical_json_hash, provider_call_key};
pub(crate) use native_approval::NativeApprovalPreparation;

use crate::orm_support::{heap_future, map_orm};
use crate::persisted_state::ToolCallState;
use crate::sha256::valid_sha256;
use std::sync::Arc;

use agql_auth::{Clock, PrincipalReferenceKind, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use sha2::{Digest, Sha256};
use time::Duration;
use uuid::Uuid;

use crate::orm_runs::{PreparedToolCallFinish, PreparedToolCallStart, PreparedToolLifecycleEvent};
use crate::persistence::*;
use crate::{
    AiApprovalBinding, AiApprovalId, AiApprovalRule, AiCanonicalActionPreview, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecisionAudit, AiEgressManifest, AiError,
    AiProviderCallResult, AiRunCompletion, AiRunLease, AiRunState, AiRuntime, AiScope,
    AiSessionAction, AiSessionId, AiSourceTrust, AiToolCallId, AiToolDescriptor, AiToolId,
    AiToolOperationDomain, AiToolOperationKind, AiToolRisk, ContentProtectionContext,
    DataClassification, GraphqlInvocationContext, ModelInputBlock, OrmAiApprovalService,
    OrmAiRunService, ToolGraphqlRequest, ToolMaturity,
};

struct ToolExecutionOutcome {
    state: AiApplicationToolCallState,
    model_output: serde_json::Value,
    classification: DataClassification,
    source_trust: AiSourceTrust,
    authorization_code: String,
    policy_version: Option<String>,
    authorization_state_digest: Option<String>,
    application_audit_ref: Option<String>,
    failure_code: Option<crate::AiApplicationToolFailureCode>,
}

struct ApprovedExecutionOutcome {
    model_output: serde_json::Value,
    classification: DataClassification,
    source_trust: AiSourceTrust,
    failure_code: Option<crate::AiApplicationToolFailureCode>,
    policy_version: Option<String>,
    authorization_digest: Option<String>,
    audit_ref: Option<String>,
}

struct BrokerToolOutcome {
    execution: ToolExecutionOutcome,
    disclosure_fingerprint: String,
}

/// Executes exact registered application queries through current auth and the
/// ordinary GraphQL resolver path, then protects and fences their results.
#[derive(Clone)]
pub struct OrmAiApplicationToolCallService {
    run_service: OrmAiRunService,
    runtime: Arc<AiRuntime>,
    egress_audit: Arc<dyn AiEgressDecisionAudit>,
    clock: Arc<dyn Clock>,
    limits: AiApplicationToolCallLimits,
    #[cfg(test)]
    automatic_mutation_fault: Option<AutomaticMutationTestFault>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutomaticMutationTestFault {
    AfterResolver,
    SerializeResult,
    BoundResult,
    ReauthorizeResult,
    ProtectResult,
    FinishResult,
}

#[derive(Clone, Copy)]
enum UnapprovedToolMode {
    ReadOnly,
    AutomaticMutation,
}

/// ORM-backed supervised mutation lifecycle around exact one-shot approvals.
///
/// The service deliberately separates model-visible discovery, preview and
/// approval staging, atomic consumption, fresh resolver authorization, and
/// result egress. It never executes model-authored GraphQL or treats approval
/// as a replacement for current application authorization.
pub struct OrmAiConsequentialToolCallService {
    application_tools: OrmAiApplicationToolCallService,
    approval_service: OrmAiApprovalService,
    preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
    provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
    rule_resolver: Option<Arc<dyn crate::AiAgentRuleResolver>>,
}

// Private phase data, not execution authority: consumption and fresh resolver
// authorization still occur in the execution phase under the current fence.
struct PreparedApprovedExecution {
    route: AiToolResultEgressRoute,
    call: Box<AiToolCallRecord>,
    scope: AiScope,
    provider_kind: String,
    provider_model: String,
    correlation_id: String,
    context: AiApplicationToolCallContext,
    policy: crate::AiContentProtectionPolicy,
    descriptor: AiToolDescriptor,
    request: ToolGraphqlRequest,
    binding: AiApprovalBinding,
    preview: AiCanonicalActionPreview,
    provenance: Option<crate::AiToolExecutionProvenance>,
    prepared: Option<crate::AiPreparedGraphqlMutation>,
    disclosure_schema_fingerprint: String,
    expected_owner_principal_kind: String,
    expected_owner_subject: String,
    /// Resolution of a broker-routed call, re-proved against current rules
    /// immediately before dispatch.
    brokered: Option<ResolvedApplicationCall>,
}

struct PreparedConsequentialRequest {
    call: PreparedToolCallStart,
    binding: AiApprovalBinding,
    preview: AiCanonicalActionPreview,
    policy: crate::AiContentProtectionPolicy,
    context: AiApplicationToolCallContext,
    tool_maturity: ToolMaturity,
}
