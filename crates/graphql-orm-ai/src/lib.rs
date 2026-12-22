//! Project-agnostic AI agent runtime for `graphql-orm` applications.
//!
//! The crate is intentionally built around default-deny capabilities:
//! resolver metadata is discovery rather than authorization, application work
//! executes through the host's authenticated GraphQL context, and external
//! data egress requires a separate explicit decision.

#[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")))]
compile_error!("enable one graphql-orm-ai persistence backend");

#[cfg(all(
    feature = "_mssql",
    not(any(feature = "mssql", feature = "mssql-rustls"))
))]
compile_error!(
    "enable `mssql` or `mssql-rustls` on graphql-orm-ai to select the SQL Server TLS implementation"
);

#[cfg(all(feature = "mssql", feature = "mssql-rustls"))]
compile_error!(
    "enable only one graphql-orm-ai SQL Server TLS feature: either `mssql` (native TLS) or `mssql-rustls` (rustls)"
);

#[cfg(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql")
))]
compile_error!(
    "the initial graphql-orm-ai schema module requires exactly one backend; explicit multi-backend schema modules are planned"
);

/// ORM backend selected by this crate's persistence feature.
#[cfg(feature = "sqlite")]
pub type AiOrmBackend = graphql_orm::prelude::SqliteBackend;
/// ORM backend selected by this crate's persistence feature.
#[cfg(feature = "postgres")]
pub type AiOrmBackend = graphql_orm::prelude::PostgresBackend;
/// ORM backend selected by this crate's persistence feature.
#[cfg(feature = "_mssql")]
pub type AiOrmBackend = graphql_orm::prelude::MssqlBackend;

#[cfg(all(test, any(feature = "postgres", feature = "_mssql")))]
#[path = "../tests/support/durable_database.rs"]
mod durable_database;
#[cfg(test)]
mod hidden_rows_test_policy;
#[cfg(test)]
mod migrated_test_database;
#[cfg(test)]
#[path = "../tests/support/query_plan.rs"]
mod query_plan;
#[cfg(test)]
#[path = "../tests/support/seeded_rows.rs"]
mod seeded_rows;

mod access;
mod agent_loop;
mod approvals;
mod attachments;
mod backup_identity;
mod sha256;
use sha256::valid_sha256;
mod budget;
mod capability_delivery;
mod configuration;
mod content_protection;
mod control_plane;
mod custody_field_policy;
mod dependent_effects;
mod domain;
mod egress;
mod entity_references;
mod execution;
mod execution_rejection;
mod harness_control_plane;
mod harness_env;
mod harness_text;
mod inbox;
mod live_delta;
#[cfg(feature = "local-harness")]
mod local_harness;
mod message_preview;
mod orm_approvals;
mod orm_attachments;
#[cfg(feature = "provider-openai-core")]
mod orm_background;
mod orm_budget;
mod orm_budget_provisioning;
mod orm_checkpoints;
mod orm_configuration;
mod orm_context_compaction;
mod orm_coordinator;
mod orm_egress;
mod orm_inbox;
mod orm_live_delta;
mod orm_native_approvals;
mod orm_pricing;
mod orm_proposals;
mod orm_provider_output;
mod orm_provider_session;
mod orm_read_bounds;
mod orm_restore;
mod orm_rules;
mod orm_run_cancellation;
mod orm_run_disposition;
mod orm_runs;
mod orm_runtime_recovery;
mod orm_session_activity;
mod orm_session_execution;
mod orm_session_retention;
mod orm_session_title_work;
mod orm_session_triage;
mod orm_sessions;
mod orm_skills;
mod orm_subscription_waits;
mod orm_subscriptions;
mod orm_supervised;
mod orm_supervised_coordinator;
mod orm_support;
mod orm_tool_result_preview;
mod orm_tools;
mod orm_ui_intents;
mod orm_usage;
mod orm_usage_rollup;
#[cfg(feature = "provider-openai-core")]
mod orm_webhooks;
mod persisted_state;
mod persistence;
mod pricing;
mod principal_projection;
mod projections;
mod proposals;
mod provider;
mod provider_activity;
mod provider_calls;
mod provider_projection;
mod provider_run;
mod provider_session;
mod providers;
mod remote_execution;
mod restore;
mod rules;
mod run_authorization;
mod run_cancellation;
mod run_disposition;
mod run_state;
mod runtime;
mod schema_upgrade;
mod secrets;
mod session_execution;
mod session_retention;
mod session_title_work;
mod session_triage;
mod sessions;
mod skills;
mod subscription_waits;
mod subscriptions;
mod telemetry;
mod tool_media;
mod tool_result_preview;
mod tools;
mod ui_intents;
mod usage;
mod usage_rollup;

pub use access::{
    AiAccessDecision, AiAccessOutcome, AiAccessPolicy, AiSessionAction, DenyAllAiAccessPolicy,
};
pub use agent_loop::{
    AiAgentContinuation, AiAgentContinuationTaskContextState, AiAgentLoopGuard, AiAgentLoopLimits,
    AiAgentLoopTurn, AiPreparedTaskContinuationContext,
};
pub use approvals::{
    AI_APPROVAL_PREVIEW_DETAILS_MAX_BYTES, AI_APPROVAL_RUN_NOT_WAITING, AiApprovalAccessEvidence,
    AiApprovalAccessPolicy, AiApprovalAction, AiApprovalBinding, AiApprovalBrokerOrigin,
    AiApprovalConnection, AiApprovalDecision, AiApprovalEdge, AiApprovalGrant,
    AiApprovalMutationRoot, AiApprovalQueryRoot, AiApprovalResourceBinding, AiApprovalService,
    AiApprovalState, AiApprovalView, AiCanonicalActionPreview, AuthorizedAiApproval,
    ConsumedAiApproval, DecideAiApprovalInput, RevokeAiApprovalInput,
};
pub use attachments::{
    AiAttachmentAcceptancePolicy, AiAttachmentCandidate, AiAttachmentCleanupReport,
    AiAttachmentCleanupService, AiAttachmentConnection, AiAttachmentEdge, AiAttachmentMutationRoot,
    AiAttachmentQueryRoot, AiAttachmentScanReport, AiAttachmentScanRequest,
    AiAttachmentScanVerdict, AiAttachmentScanner, AiAttachmentService, AiAttachmentUploadService,
    AiAttachmentUploadTicket, AiAttachmentView, AiProviderAttachmentRequest,
    AiProviderAttachmentResolver, AiProviderFileDeletionRequest, AiProviderFileDeletionService,
    AiResolvedProviderAttachment, CreateAiAttachmentUploadInput,
    DenyAllAiAttachmentAcceptancePolicy,
};
pub(crate) use attachments::{valid_mime, valid_safe_reference};
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub use backup_identity::AiBackupRestoreError;
pub use backup_identity::{
    AI_BACKUP_SCHEMA_MODULE_IDENTITY_FORMAT_VERSION, AI_BACKUP_SCHEMA_MODULE_IDENTITY_KEY,
    AiBackupRestorePreflight, AiBackupRestorePreflightDecision, AiBackupRestorePreflightError,
    AiBackupSchemaModuleIdentity, AiGuardedRestoreError,
    MAX_AI_BACKUP_SCHEMA_MODULE_IDENTITY_BYTES,
};
pub use budget::{
    AiBudgetAmounts, AiBudgetReconciliation, AiBudgetReconciliationOutcome,
    AiBudgetReconciliationResult, AiBudgetReservation, AiBudgetReservationRequest,
    AiBudgetReservationState, AiBudgetService, AiUsageRecordingDetails,
    AuthorizedBudgetReservation,
};
pub use capability_delivery::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET,
    AI_CAPABILITY_BROWSE_PAGE_MAXIMUM, AI_CAPABILITY_BROWSE_POLICY_BATCH,
    AI_CAPABILITY_BROWSE_TOOL_ID, AI_CAPABILITY_CLIENT_DEFERRED_DISCOVERY_VERSION,
    AI_CAPABILITY_CONSEQUENTIAL_UNROUTED, AI_CAPABILITY_DESCRIBE_TOOL_ID,
    AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID, AI_CAPABILITY_DISCOVER_TOOL_ID,
    AI_CAPABILITY_DISCOVERY_AUTHORIZATION_CONCURRENCY, AI_CAPABILITY_DISCOVERY_TOO_BROAD,
    AI_CAPABILITY_EXECUTE_TOOL_ID, AI_CAPABILITY_MAXIMUM_BROKERED_STATIC_TOOLS,
    AI_CAPABILITY_MAXIMUM_CONTINUATION_PAGES, AI_CAPABILITY_MAXIMUM_CONTINUATIONS,
    AI_CAPABILITY_OPERATION_INVALID, AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE,
    AI_CAPABILITY_SUBSCRIPTION_UNROUTED, AI_CAPABILITY_TYPE_UNKNOWN, AiCapabilityAuthorityDecision,
    AiCapabilityAuthorityPolicy, AiCapabilityBrokerAmplification, AiCapabilityBrokerOperation,
    AiCapabilityBrokerSession, AiCapabilityContinuation, AiCapabilityDeliveryDecision,
    AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode, AiCapabilityDeliverySurface,
    AiCapabilityDeliveryTurn, AiCapabilityDescribedOperation, AiCapabilityDescription,
    AiCapabilityDiscoveryBroker, AiCapabilityDiscoveryDecision, AiCapabilityExecution,
    AiCapabilityRevocationVersion, AiCapabilityRunBinding, AiCapabilityTypeRequest,
    AiCurrentCapabilityIndex, AiCurrentCapabilityIndexSet, AiLoadedCapabilityBinding,
    AiProviderCapabilitySessionBinding, capability_broker_definitions, capability_definition_bytes,
    capability_provider_alias, plan_capability_delivery, prepare_capability_delivery_surface,
    prepare_client_deferred_continuation, select_capability_delivery_mode,
};
pub use configuration::{
    AiBudgetIntervalInput, AiBudgetPolicyCapacityView, AiBudgetPolicyView,
    AiBudgetReservationCapacityView, AiBudgetScopeCapacityView, AiConfigurationAccessPolicy,
    AiConfigurationAction, AiConfigurationMutationRoot, AiConfigurationQueryRoot,
    AiConfigurationService, AiContentProtectionModeInput, AiContentProtectionPolicyView,
    AiOpenAiCompatibleProfileInput, AiOpenAiCompatibleProfileView, AiProviderDnsResolver,
    AiProviderEndpointPolicy, AiProviderKindInput, AiProviderProfileView, AiRetentionPolicyView,
    ReclaimAiBudgetReservationInput, RemoveAiProviderCredentialInput,
    SetAiContentProtectionPolicyInput, SetAiProviderCredentialInput, SetAiRetentionPolicyInput,
    UpsertAiBudgetPolicyInput, UpsertAiProviderProfileInput,
};
pub use content_protection::{
    AiContentProtectionMode, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, ContentProtectionContext, ContentProtectionError,
    DatabaseManagedContentProtector, ProtectedContentEnvelope,
};
pub use control_plane::ai_control_plane_root_fields;
pub use dependent_effects::{
    AiDependentEffect, AiDependentEffectKind, AiDependentEffectPolicy, AiDependentEffectRefusal,
};
pub use domain::{
    AI_SCOPE_COMPONENT_MAX_UTF8_BYTES, AI_SCOPE_COMPONENT_MAX_UTF16_UNITS,
    AI_SCOPE_KIND_MAX_UTF8_BYTES, AI_SCOPE_MAX_COMBINED_UTF16_BYTES, AiApprovalId,
    AiBudgetReservationId, AiEgressDecisionId, AiProposalId, AiRunId, AiScope, AiSessionId,
    AiSubscriptionWaiterId, AiToolCallId, ai_scope_key,
};
pub use egress::{
    AiDeploymentEgressBoundary, AiDestinationTrust, AiEgressCapability, AiEgressDecision,
    AiEgressDecisionAudit, AiEgressManifest, AiEgressOutcome, AiEgressPolicy, AiEgressReason,
    AuthorizedEgress, DenyAllEgressPolicy,
};
pub use entity_references::{
    AI_ENTITY_REFERENCE_BLOCK_KIND, AI_ENTITY_REFERENCE_ENVELOPE_RESERVED_BYTES,
    AI_ENTITY_REFERENCE_MODEL_BLOCK_TYPE, AI_ENTITY_REFERENCE_PROVENANCE,
    AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE, AiEntityReferenceInput, AiEntityReferenceLimits,
    AiEntityReferenceNotice, AiEntityReferenceNoticeCode, AiEntityReferenceRegistry,
    AiEntityReferenceResolver, AiEntityReferenceUse, AiMessageEntityReferenceInput,
    AiResolvedEntityReference, ModelDispatchReferences, ModelDispatchRequest,
    is_entity_reference_block_kind, withhold_request_entity_references,
};
pub use execution::{
    AiRegisteredToolExecutionBinding, AiRegisteredToolExecutionKind, AiToolExecutionProvenance,
    AuthenticatedGraphqlExecutor, AuthenticatedToolBridge, GraphqlExecutionTarget,
    GraphqlExecutionTargetClass, GraphqlExecutionTargetRegistry, GraphqlInvocationContext,
    GraphqlRequestContext, GraphqlRequestContextFactory, ToolGraphqlRequest, ToolGraphqlResponse,
};
pub use graphql_orm_ai_tool_profiles::{
    AI_CAPABILITY_ENTITY_VERSION, AI_CAPABILITY_INDEX_SET_VERSION, AI_CAPABILITY_INDEX_VERSION,
    AI_CAPABILITY_SELECTION_TYPE, AI_CAPABILITY_SIGNATURE_VERSION, AI_CAPABILITY_TYPE_PAGE_DEFAULT,
    AI_CAPABILITY_TYPE_PAGE_MAXIMUM, AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES,
    AI_GRAPHQL_MUTATION_CAPABILITY_VERSION, AI_GRAPHQL_QUERY_CAPABILITY_VERSION,
    AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES, AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
    AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH, AI_GRAPHQL_TOOL_MANIFEST_EXTENSION_NAME,
    AI_GRAPHQL_TOOL_MANIFEST_VERSION, AI_PLAN_SCHEMA_TYPE_REFERENCE_PREFIX,
    AI_PLAN_SCHEMA_TYPES_KEY, AiApprovalRule, AiBrowserResultPreviewPolicy,
    AiCapabilityAggregateFeatures, AiCapabilityCandidateOperation, AiCapabilityIndex,
    AiCapabilityIndexEntry, AiCapabilityIndexLimits, AiCapabilityIndexSet,
    AiCapabilityIndexSetLimits, AiCapabilityIndexSetSearchResult, AiCapabilityKind,
    AiCapabilityOperationMember, AiCapabilityOperationShape, AiCapabilityRankedMatch,
    AiCapabilityRelationshipSummary, AiCapabilityScalarSummary, AiCapabilitySearchCandidate,
    AiCapabilitySearchQuery, AiCapabilitySearchResult, AiCapabilitySignature,
    AiCompactGraphqlQueryPlan, AiCompactGraphqlSubscriptionPlan, AiCompiledGraphqlMutation,
    AiCompiledGraphqlQuery, AiCompiledGraphqlSubscription, AiCustomInputDisclosure,
    AiCustomInputFieldCoordinate, AiCustomOperationCoordinate, AiDataSourceRef,
    AiDisclosureDisposition, AiDisclosureError, AiDisclosureEvaluation, AiDisclosureListIdentity,
    AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape, AiError,
    AiGeneratedGraphqlOperationPolicy, AiGraphqlArgumentPlan, AiGraphqlArgumentValue,
    AiGraphqlCapabilityDiagnostic, AiGraphqlCapabilityExclusion,
    AiGraphqlCapabilityExclusionReason, AiGraphqlMutationCapability,
    AiGraphqlMutationCapabilityCatalog, AiGraphqlProfileInput, AiGraphqlProfileInputType,
    AiGraphqlQueryCapability, AiGraphqlQueryCapabilityCatalog, AiGraphqlQueryCapabilityLimits,
    AiGraphqlQueryCapabilityOptions, AiGraphqlQueryPageInfo, AiGraphqlQueryPlan,
    AiGraphqlQueryPlanCorrection, AiGraphqlQueryPlanFailureCode, AiGraphqlRelationshipQueryPlan,
    AiGraphqlResultRecordCostEstimate, AiGraphqlRootType, AiGraphqlSelection,
    AiGraphqlSubscriptionCapability, AiGraphqlSubscriptionCapabilityCatalog,
    AiGraphqlSubscriptionCapabilityLimits, AiGraphqlSubscriptionCondition,
    AiGraphqlSubscriptionPlan, AiGraphqlToolManifest, AiGraphqlToolManifestBuilder,
    AiGraphqlToolManifestCatalog, AiGraphqlToolManifestEntry, AiGraphqlToolManifestSet,
    AiGraphqlToolProfile, AiGraphqlToolSource, AiProviderEndpointPathError, AiRetryRefusalReason,
    AiSharedTypePlanSchema, AiSourceTrust, AiToolDescriptor, AiToolId, AiToolImageFieldBindings,
    AiToolOperationDomain, AiToolOperationKind, AiToolResultMediaLimits, AiToolResultMediaPolicy,
    AiToolRisk, AiValidatedGraphqlToolManifestEntry, DataClassification,
    DenyAllAiGeneratedGraphqlOperationPolicy, GraphqlExecutionTargetId,
    GraphqlGeneratedOperationBinding, GraphqlGeneratedOperationKind, GraphqlOperationContract,
    GraphqlSemanticOperationBinding, RECEIVER_PURPOSE_CLAIM, ReceiverPurposeMetadata,
    ReceiverPurposeV1, ToolExecutionError, ToolMaturity, ToolPreExecutionRejection,
    ToolPreExecutionRejectionReason, canonical_json_hash, exact_document_hash,
    finished_schema_fingerprint, stable_graphql_document_hash,
    validate_graphql_document_nesting_depth, validate_graphql_tool_against_finished_schema,
};
pub use harness_control_plane::{
    AiHarnessAccountService, AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowState, AiHarnessAuthFlowStateView,
    AiHarnessAuthFlowStatus, AiHarnessAuthInteraction, AiHarnessAuthInteractionKind,
    AiHarnessAuthInteractionView, AiHarnessAuthUrl, AiHarnessCapabilitiesView,
    AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction,
    AiHarnessCredentialFieldDescriptor, AiHarnessCredentialFieldKind, AiHarnessCredentialOwner,
    AiHarnessDiscoveryService, AiHarnessDriverKind, AiHarnessHttpsUrl, AiHarnessInstallOrigin,
    AiHarnessInstanceId, AiHarnessInstanceLockGuard, AiHarnessInstanceLockRegistry,
    AiHarnessMaintenanceService, AiHarnessModelCapabilitiesView, AiHarnessModelCatalogEntry,
    AiHarnessModelCatalogEntryView, AiHarnessModelCatalogService, AiHarnessMutationRoot,
    AiHarnessPooledQuotaView, AiHarnessPooledQuotaWindowView, AiHarnessQueryRoot,
    AiHarnessQuotaService, AiHarnessQuotaSnapshot, AiHarnessQuotaUpdate, AiHarnessReadiness,
    AiHarnessUpdateAdvisory, AiHarnessUpdateArgvPlan, AiHarnessUpdateOutcome, AiHarnessUsageAccess,
    AiInstalledHarnessView, AiPooledQuotaInstanceWindowView, AiProviderOptionChoice,
    AiProviderOptionDescriptor, AiProviderOptionDescriptorView, AiProviderOptionKind,
    AiProviderOptionRole, AiQuotaPatch, AiQuotaResetCreditsView, AiQuotaUnavailableReason,
    AiQuotaWindow, AiQuotaWindowKind, ApplyAiHarnessUpdateInput, CancelAiHarnessAuthFlowInput,
    DenyAllAiHarnessControlPlaneAccessPolicy, MAX_AI_HARNESS_CATALOG_TOTAL_CHOICES,
    MAX_AI_HARNESS_CATALOG_TOTAL_OPTIONS, MAX_AI_HARNESS_COMMAND_BYTES,
    MAX_AI_HARNESS_CREDENTIAL_FIELDS, MAX_AI_HARNESS_DISPLAY_BYTES,
    MAX_AI_HARNESS_DRIVER_KIND_BYTES, MAX_AI_HARNESS_IDENTIFIER_BYTES, MAX_AI_HARNESS_INSTANCES,
    MAX_AI_HARNESS_MODEL_OPTIONS, MAX_AI_HARNESS_MODELS, MAX_AI_HARNESS_OPTION_CHOICES,
    MAX_AI_HARNESS_QUOTA_MODEL_IDS, MAX_AI_HARNESS_QUOTA_WINDOWS,
    MAX_AI_HARNESS_SECRET_INPUT_BYTES, MAX_AI_HARNESS_TERMINAL_OUTPUT_BYTES,
    MAX_AI_HARNESS_UPDATE_ARGV, MAX_AI_HARNESS_URL_BYTES, SetAiHarnessUsageAccessInput,
    SignOutAiHarnessAccountInput, StartAiHarnessAuthFlowInput, SubmitAiHarnessAuthCallbackInput,
    SubmitAiHarnessAuthCredentialFieldInput, SubmitAiHarnessAuthCredentialsInput,
    apply_quota_update, authorize_harness_control_plane_action, pool_harness_quotas,
    resolve_quota_after_probe,
};
pub use harness_env::{
    AiHarnessEnvironmentAllowlist, MAX_AI_HARNESS_ENVIRONMENT_ALLOWLIST_ENTRIES,
    MAX_AI_HARNESS_ENVIRONMENT_NAME_BYTES, MAX_AI_HARNESS_ENVIRONMENT_VALUE_BYTES,
    validate_harness_environment_entry, validate_harness_environment_variable_name,
};
pub use inbox::{
    AiInboxEventEnvelope, AiInboxEventPage, AiInboxEventStream, AiInboxEventView,
    AiInboxPruningReport, AiInboxPruningService, AiInboxService, AiInboxWakeup,
};
pub use live_delta::{
    AiLiveDeltaBatch, AiLiveDeltaCoalescer, AiLiveDeltaCoalescerLimits, AiLiveDeltaKind,
    AiLiveDeltaPersistenceContext, AiLiveDeltaSink,
};
#[cfg(feature = "local-harness")]
pub use local_harness::{
    AiJsonLinesLocalHarnessDriver, AiLocalHarnessDriver, AiLocalHarnessLimits,
    AiLocalHarnessProcess, AiLocalHarnessProcessError, AiLocalHarnessProcessLauncher,
    AiLocalHarnessProcessOutput, AiLocalHarnessProvider, AiLocalHarnessRegistration,
    AiLocalHarnessRegistry,
};
pub use orm_approvals::{
    AI_APPROVAL_LIFETIME_CEILING, AI_DEFAULT_MAXIMUM_APPROVAL_LIFETIME, AiApprovalServiceLimits,
    AiApprovalWaitPolicyContext, AiApprovalWaitPolicyDecision, AiApprovalWaitReconciliationLimits,
    AiApprovalWaitReconciliationPolicy, AiApprovalWaitReconciliationReport, AiConsumedApproval,
    AiRequestedApproval, OrmAiApprovalService, OrmAiApprovalWaitReconciliationService,
};
pub use orm_attachments::{
    AiAttachmentCleanupLimits, AiAttachmentServiceLimits, OrmAiAttachmentService,
};
#[cfg(feature = "provider-openai-core")]
pub use orm_background::{
    AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundReconciliationLimits,
    AiOpenAiBackgroundReconciliationWindows, AiOpenAiBackgroundRetrievalAttempt,
    AiOpenAiBackgroundRetrievalFailure, AiOpenAiBackgroundRetrievalLimits,
    AiOpenAiBackgroundRetrievalObservation, AiOpenAiBackgroundRetrievalRoute,
    AiOpenAiBackgroundSubmission, AiOpenAiBackgroundTerminalOutcome,
    OrmAiOpenAiBackgroundReconciliationService, OrmAiOpenAiBackgroundRetrievalService,
    OrmAiOpenAiBackgroundSubmissionService, OrmAiOpenAiBackgroundTerminalService,
};
pub use orm_budget::{AiBudgetServiceLimits, OrmAiBudgetService};
pub use orm_budget_provisioning::{
    AI_DEPLOYMENT_ACTOR_KIND, AI_DEPLOYMENT_BUDGET_POLICY_ACTION, AiDeploymentActor,
    AiDeploymentBudgetPolicy, AiDeploymentBudgetPolicyOutcome, OrmAiBudgetPolicyProvisioner,
};
pub use orm_checkpoints::{
    AiAdoptedSupervisedProviderTurn, AiAdoptedSupervisedToolBatch, AiCoordinatorCheckpointLimits,
    AiProtectedSupervisedToolBatch, OrmAiCoordinatorCheckpointService,
};
pub use orm_configuration::{
    AiBudgetPolicyManagementLimits, AiBudgetReclamationLimits, AiPendingSecretCleanup,
    AiPendingSecretCleanupPage, AiProviderProfileEndpointIssue, OrmAiConfigurationService,
};
pub use orm_context_compaction::{
    AiContextCompactionLimits, AiContextSourceMessage, AiLoadedContextCheckpoint,
    AiPersistedContextCheckpoint, AiPreparedContextCompaction, OrmAiContextCompactionService,
};
pub use orm_coordinator::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedReadOnlyToolBatch, AiAgentCheckpointAdopter,
    AiAgentCheckpointWriter, AiAgentProviderOutputWriter, AiAgentProviderTurnExecutor,
    AiAgentReadOnlyToolExecutor, AiAgentRecoveryPhase, AiAgentRuleResolver, AiAgentRunControl,
    AiProviderSessionDeferralReason, AiReadOnlyAgentCoordinator, AiReadOnlyAgentCoordinatorLimits,
    AiReadOnlyAgentRunOutcome, AiReadOnlyAgentTurnPlan, AiReadOnlyAgentTurnPlanner,
};
pub use orm_egress::OrmAiEgressDecisionAudit;
pub use orm_inbox::{AiInboxPruningLimits, OrmAiInboxPruningService, OrmAiInboxService};
pub use orm_live_delta::{AiLiveDeltaPersistenceLimits, OrmAiLiveDeltaService};
pub use orm_native_approvals::{
    AiNativeToolControlKind, AiNativeToolControlReceipt, AiPreparedNativeApproval,
};
pub use orm_pricing::{AiPricingCatalogManagementLimits, OrmAiPricingService};
pub use orm_proposals::{AiPersistedProposal, AiProposalServiceLimits, OrmAiProposalService};
pub use orm_provider_output::{
    AiPersistedProviderOutput, AiProviderOutputLimits, OrmAiProviderOutputService,
};
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use orm_provider_session::AiProviderSessionBindingRecord;
// Preserve the macro-generated GraphQL companion types previously leaked by
// `pub use orm_provider_session::*;` for SemVer compatibility.
pub use orm_provider_session::{
    AiProviderSessionBindingRecordAggregateField, AiProviderSessionBindingRecordChangedEvent,
    AiProviderSessionBindingRecordConnection, AiProviderSessionBindingRecordEdge,
    AiProviderSessionBindingRecordKey, AiProviderSessionBindingRecordMutations,
    AiProviderSessionBindingRecordOrderByInput, AiProviderSessionBindingRecordOrderField,
    AiProviderSessionBindingRecordQueries, AiProviderSessionBindingRecordResult,
    AiProviderSessionBindingRecordSubscriptions, AiProviderSessionBindingRecordWhereInput,
    CreateAiProviderSessionBindingRecordInput, DeleteGraphqlOrmAiProviderSessionBindingsResult,
    OrmAiProviderSessionService, UpdateAiProviderSessionBindingRecordInput,
    UpdateGraphqlOrmAiProviderSessionBindingsResult,
};
pub use orm_restore::{
    AiRestoreAttachmentMetadataAuditLimits, AiRestoreCollectorLimits, AiRestorePolicyAuditLimits,
    OrmAiRestoreFactCollector,
};
pub use orm_rules::{
    AiCurrentRuleResolverLimits, DeploymentAiCurrentRuleResolver, OrmAiCurrentRuleResolver,
    OrmAiRulePolicyService,
};
pub use orm_run_cancellation::{AiRunCancellationLimits, OrmAiRunCancellationService};
pub use orm_run_disposition::{AiRunDispositionLimits, OrmAiRunDispositionService};
#[cfg(test)]
pub(crate) use orm_runs::PreparedCoordinatorCheckpoint;
pub use orm_runs::{
    AiApprovedRunClaim, AiRunCompletion, AiRunLease, AiRunRecoveryReport, AiRunServiceLimits,
    OrmAiRunService,
};
pub use orm_runtime_recovery::{
    AiAppliedRestore, AiRuntimeClosureCounts, AiRuntimeEpochAnchor, AiRuntimeEpochAnchorStore,
    OrmAiRuntimeRecoveryService,
};
pub use orm_session_execution::OrmAiRunExecutionSelectionReader;
pub use orm_session_retention::{AiSessionRetentionLimits, OrmAiSessionRetentionService};
pub use orm_session_title_work::{AiSessionTitleWorkLimits, OrmAiSessionTitleWorkService};
pub use orm_session_triage::{AiSessionTriageLimits, OrmAiSessionTriageService};
pub use orm_sessions::{AiSessionServiceLimits, OrmAiSessionService};
pub use orm_skills::{AiLegacySkillSchema, OrmAiSkillCatalogService};
pub use orm_subscription_waits::{
    AiRegisteredSubscriptionWait, AiSubscriptionCheckpointAdopter, AiSubscriptionResultRefusal,
    AiSubscriptionWaitClaim, AiSubscriptionWaitLimits, AiSubscriptionWaitRegistrationContext,
    AiSubscriptionWaitWorkerOutcome, AiSupervisedSubscriptionCheckpointControl,
    AiWithheldSubscriptionResult, OrmAiSubscriptionWaitService,
    orm_subscription_capability_options,
};
pub use orm_subscriptions::OrmAiSubscriptionService;
pub use orm_supervised::{AiSupervisedResumeOutcome, OrmAiSupervisedResumeService};
pub use orm_supervised_coordinator::{
    AiAdoptedClassifiedMutationBatch, AiAgentAutomaticMutationExecutor,
    AiAgentSupervisedApprovalStager, AiAgentSupervisedCheckpointControl,
    AiAgentSupervisedResumeExecutor, AiSupervisedAgentCoordinator,
    AiSupervisedAgentCoordinatorLimits, AiSupervisedAgentRunOutcome, AiSupervisedAgentTurnPlan,
    AiSupervisedAgentTurnPlanner, AiSupervisedApprovalWait,
};
pub use orm_tool_result_preview::OrmAiToolCallResultPreviewService;
pub use orm_tools::{
    AiApplicationToolCallContext, AiApplicationToolCallLimits, AiApplicationToolCallState,
    AiApplicationToolDisposition, AiCanonicalActionPreviewBuilder, AiConsequentialToolCallOutcome,
    AiDurableApplicationToolOutcome, AiPersistedApplicationToolCall,
    AiRequestedConsequentialToolCall, AiToolResultEgressRoute, OrmAiApplicationToolCallService,
    OrmAiConsequentialToolCallService,
};
pub use orm_ui_intents::{AiUiIntentDeliveryLimits, OrmAiUiIntentDeliveryService};
pub use orm_usage::OrmAiUsageService;
pub use orm_usage_rollup::{
    AiUsageRollupLimits, OrmAiExternalUsageIngestionService, OrmAiUsageRollupService,
};
#[cfg(feature = "provider-openai-core")]
pub use orm_webhooks::{
    AiProviderWebhookReceiptOutcome, AiTrustedWorkerEntityFallback,
    OrmAiProviderWebhookReceiptService,
};
pub use persistence::{
    AI_SCHEMA_MODULE_ID, AI_SCHEMA_MODULE_VERSION, AI_TABLE_NAMESPACE, AiSchemaModule,
};
pub use pricing::{
    AiPricedBuiltinToolKind, AiPricingCatalogService, AiPricingCostBreakdown, AiPricingPolicyView,
    AiPricingQuoteRequest, AiPricingQuoteService, CreateAiPricingPolicyInput,
};
pub use principal_projection::{
    AiPrincipalNamespace, AiPrincipalProjection, AiPrincipalProjector,
    MAX_AI_PRINCIPAL_NAMESPACE_BYTES,
};
pub use projections::*;
pub use proposals::{
    AiProposalAccessPolicy, AiProposalAction, AiProposalAppliedOutcome, AiProposalCatalog,
    AiProposalConnection, AiProposalDraft, AiProposalEdge, AiProposalMutationRoot,
    AiProposalOutcomeRecorder, AiProposalQueryRoot, AiProposalReviewDecision, AiProposalService,
    AiProposalTypeDescriptor, AiProposalTypeId, AiProposalView, ReviewAiProposalInput,
    ValidatedAiProposal,
};
pub use provider::{
    AI_APPLICATION_TOOL_FAILURE_VERSION, AI_EGRESS_RETENTION_PROVIDER_RESPONSE,
    AiApplicationToolFailureCode, AiApplicationToolFailureEnvelope, AiProvider,
    AiProviderBoundTurnRejection, AiProviderDispatchOutcome, AiProviderDispatchPhase,
    AiProviderFailureCategory, AiProviderFailureDiagnosticSink, AiProviderLaunchRefusal,
    AiProviderRetainedTurnRejection, AiProviderUnusedSessionReason, ModelBuiltinTool,
    ModelContinuation, ModelContinuationMode, ModelConversationMessage, ModelConversationToolCall,
    ModelInputBlock, ModelReasoningEffort, ModelReasoningEffortProfile,
    ModelReasoningSummaryRequest, ModelRequest, ModelToolDefinition, ModelWebSearchDomainPolicy,
    ProviderAdapterId, ProviderBackgroundBinding, ProviderBackgroundObservation,
    ProviderBackgroundRetrievalBinding, ProviderBackgroundRetrievalContext,
    ProviderBackgroundStatus, ProviderBackgroundSubmission, ProviderBackgroundUsage,
    ProviderCapabilities, ProviderCitation, ProviderDynamicToolCall, ProviderDynamicToolResponder,
    ProviderDynamicToolResult, ProviderError, ProviderEvent, ProviderEventStream,
    ProviderInvalidDynamicToolCall, ProviderKind, ProviderRequestContext,
    classify_safe_application_tool_error,
};
pub use provider_activity::{
    AiProviderActivity, AiProviderActivityCoalescer, AiProviderActivityPayload,
    AiProviderActivitySink,
};
pub use provider_calls::{
    AiProviderAttachmentResolutionLimits, AiProviderBuiltinUsage, AiProviderCallExecutor,
    AiProviderCallLimits, AiProviderCallPlan, AiProviderCallResult, AiProviderDynamicToolExecution,
    AiProviderDynamicToolOutcome, AiProviderEgressRequirement, AiProviderToolCall,
    AiProviderUsageAccounting, AiProviderUsageObservation, AiSubscriptionAdmissionFailure,
    AiUnstartedStaticOfferingReplan,
};
pub use provider_projection::{OPENAI_STRICT_TOOL_PROJECTION_VERSION, OpenAiStrictToolProjection};
pub use provider_run::{
    AiProviderRunBinding, AiProviderRunCloseOutcome, AiProviderRunCloseReason,
    AiProviderRunInterruptOutcome, AiRunInterruptSettlement,
};
#[cfg(any(
    test,
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code"
))]
pub(crate) use provider_session::AiProviderSessionActivation;
pub use provider_session::{
    AiOpenedProviderSession, AiProviderSessionAbsenceProof, AiProviderSessionBindRequest,
    AiProviderSessionBindingView, AiProviderSessionClaim, AiProviderSessionCleanupClaim,
    AiProviderSessionCommit, AiProviderSessionCursor, AiProviderSessionDeletionRequest,
    AiProviderSessionDeletionRouter, AiProviderSessionDeletionService, AiProviderSessionDescriptor,
    AiProviderSessionLimits, AiProviderSessionParkedWait, AiProviderSessionRebindAuthorization,
    AiProviderSessionRunDisposition, AiProviderSessionService, AiProviderSessionState,
    AiProviderSessionTurnPlan, AiProviderSessionWaitIdentity, AiProviderSessionWaitKind,
    AiProviderSessionWaitParkRequest, AiProviderStaticOfferingResetRequest,
};
pub(crate) use provider_session::{parse_provider_kind, provider_kind_value};
pub use providers::MockProvider;
#[cfg(feature = "provider-antigravity-acp")]
pub use providers::{
    AI_ANTIGRAVITY_ACP_PROFILE_ID, AiAntigravityAcpExecutionMode, AiAntigravityAcpPlatform,
    AiAntigravityAcpProvider, AiAntigravityAcpRegistration, AiAntigravityAcpReleaseManifestEntry,
    AiAntigravityAcpUsage, AiAntigravityInteractiveAuthorizer, AiAntigravityInteractiveGrant,
    AiAntigravityInteractiveGrantRequest, AiAntigravityInteractiveGrantService,
    AiAntigravityUiSessionHandle, AiAntigravityUiSessionObserver,
};
#[cfg(feature = "provider-codex-app-server")]
pub use providers::{
    AI_CODEX_APP_SERVER_PROTOCOL_V2, AiCodexAppServerBootstrapInstructions,
    AiCodexAppServerInbound, AiCodexAppServerLaunchProfile, AiCodexAppServerLaunchedProcess,
    AiCodexAppServerModelToolMode, AiCodexAppServerProtocolActor, AiCodexAppServerProvider,
    AiCodexAppServerRegistration, AiCodexAppServerRunLimits, AiCodexAppServerRunPool,
    AiCodexAppServerRunProcess, AiCodexAppServerRunProcessFactory,
    AiCodexAppServerSupportedVersions, AiCodexAppServerTurnDispatch, AiCodexAppServerTurnInput,
    AiCodexAppServerVersionObservation, AiCodexAppServerVersionReadiness,
    AiCodexAppServerWebSearchTurnConfig, AiCodexAppServerWriter,
};
#[cfg(feature = "provider-claude-code")]
pub use providers::{
    AiClaudeCodeDeletionService, AiClaudeCodeLaunchProfile, AiClaudeCodeLaunchedProcess,
    AiClaudeCodeProcessFactory, AiClaudeCodePromptInput, AiClaudeCodeProvider,
    AiClaudeCodeRegistration, AiClaudeCodeRetainedSessions, AiClaudeCodeRunProcess,
    AiClaudeCodeSdkBroker, AiClaudeCodeSdkInbound, AiClaudeCodeSessionLaunch,
    AiClaudeCodeSupportedVersions, AiClaudeCodeUsage, AiClaudeCodeVersionObservation,
    AiClaudeCodeVersionReadiness, AiClaudeCodeWireProcess, AiClaudeCodeWireTransport,
};
#[cfg(feature = "provider-grok-acp")]
pub use providers::{
    AiGrokAcpDeletionService, AiGrokAcpLaunchedProcess, AiGrokAcpProcessFactory,
    AiGrokAcpPromptInput, AiGrokAcpProvider, AiGrokAcpRegistration, AiGrokAcpRunProcess,
    AiGrokAcpSdkBroker, AiGrokAcpSdkInbound, AiGrokAcpUsage, AiGrokAcpWireProcess,
    AiGrokAcpWireTransport,
};
#[cfg(feature = "provider-anthropic-core")]
pub use providers::{AnthropicProvider, AnthropicProviderConfig};
#[cfg(feature = "provider-chat-completions-core")]
pub use providers::{
    ChatCompletionsCapabilities, ChatCompletionsProvider, ChatCompletionsProviderConfig,
};
#[cfg(feature = "provider-ollama-core")]
pub use providers::{OllamaProvider, OllamaProviderConfig};
#[cfg(feature = "provider-openai-compatible-core")]
pub use providers::{
    OpenAiCompatibleCapabilities, OpenAiCompatibleProvider, OpenAiCompatibleProviderConfig,
};
#[cfg(feature = "provider-openai-core")]
pub use providers::{
    OpenAiFileDeletionService, OpenAiProvider, OpenAiProviderConfig, OpenAiStoredResponseDeletion,
    OpenAiStoredResponseDeletionService, OpenAiVerifiedWebhookEvent, OpenAiWebhookEventKind,
    OpenAiWebhookHeaders, OpenAiWebhookVerifier, OpenAiWebhookVerifierLimits,
};
#[cfg(feature = "provider-xai-core")]
pub use providers::{XAiProvider, XAiProviderConfig};
pub use remote_execution::{
    AiRemoteAuthenticatedGraphqlAdapter, AiRemoteGraphqlAuthority, AiRemoteGraphqlAuthorityIssuer,
    AiRemoteGraphqlCapabilityBinding, AiRemoteGraphqlCapabilityKind,
    AiRemoteGraphqlDelegationRequest, AiRemoteGraphqlExecutionLimits,
    AiRemoteGraphqlOperationPolicy, AiRemoteGraphqlTransport,
};
pub use restore::{
    AiCollectedRestoreFacts, AiCollectedRestorePlan, AiExternalEffectState, AiRestoreAuditKind,
    AiRestoreAuditStatus, AiRestoreIssue, AiRestoreIssueSeverity, AiRestorePlan,
    AiRestoreReconciler, AiRestoreSnapshotFacts, AiRestoredCoordinatorCheckpoint, AiRestoredRun,
    AiRestoredRunAction, AiRestoredRunDisposition,
};
pub use rules::{
    AiAgentRuleResolution, AiAppliedRuleLayer, AiResolvedRuleSet, AiRuleAccessPolicy, AiRuleAction,
    AiRuleApprovalRequirement, AiRuleBudgetCeilings, AiRuleBudgetInput, AiRuleClassificationInput,
    AiRuleConstraints, AiRuleDeploymentLimits, AiRuleHierarchyResolver, AiRuleMutationRoot,
    AiRulePolicyService, AiRulePolicyView, AiRuleProviderCapability, AiRuleQueryRoot,
    AiRuleRunUsage, AiRuleToolMaturityInput, SetAiRulePolicyInput,
};
pub use run_authorization::{AiRunAuthorization, AiRunAuthorizationIssuer};
pub use run_cancellation::{
    AiRunCancellation, AiRunCancellationHub, AiRunCancellationService, AiRunCancellationView,
    CancelAiRunInput,
};
pub use run_disposition::{
    AcknowledgeAiRunFailureInput, AiRunDisposition, AiRunDispositionService, AiRunDispositionView,
    AiRunRetryRefusal, RetryAiRunInput,
};
pub use run_state::{
    AI_RUN_FAILURE_VERSION, AiRunFailure, AiRunLeaseMachine, AiRunRetryAdmission,
    AiRunRetryEvidence, AiRunState, AiRunTerminalEvent, AiRunTransitionError, classify_run_retry,
    is_initial_planning_failure_code,
};
pub use runtime::{
    AiPreparedGraphqlMutation, AiRuntime, AiRuntimeBuilder, AiRuntimeReadinessProof,
    AiRuntimeReadinessReport, AiRuntimeStartGate, AiToolExecutionResult, AiToolPreauthorization,
};
pub use secrets::{AiSecretStore, EnvironmentSecretStore, SecretError, SecretRef};
pub use session_execution::{
    AiRunExecutionSelectionReader, AiSessionExecutionSelection, AiSessionExecutionSelectionInput,
    AiSessionExecutionSelectionResolver, AiSessionProviderKind,
    PinAiSessionExecutionSelectionInput,
};
pub use session_retention::{
    AiSessionRetentionReport, AiSessionRetentionService, AiStoredProviderResponseDeletionRequest,
    AiStoredProviderResponseDeletionService, AiStoredResponseCleanupLimits,
    AiStoredResponseCleanupReport,
};
pub use session_title_work::{
    AiSessionTitleCommitOutcome, AiSessionTitleWorkClaim, AiSessionTitleWorkInput,
    AiSessionTitleWorkService,
};
pub use session_triage::{
    AiSessionSettledOverride, AiSessionSnoozeWakeupReport, AiSessionSnoozeWakeupService,
    AiSessionTriageEntry, AiSessionTriageFilterInput, AiSessionTriagePage, AiSessionTriageService,
    AiSessionTriageView, AiSessionVisitView, MarkAiSessionUnreadInput, MarkAiSessionVisitedInput,
    PinAiSessionInput, SettleAiSessionInput, SnoozeAiSessionInput, UnpinAiSessionInput,
    UnsettleAiSessionInput, UnsnoozeAiSessionInput,
};
pub use sessions::{
    AiConversationBootstrap, AiConversationProviderActivitySummary, AiConversationRunSummary,
    AiConversationToolCallSummary, AiMessageBlockView, AiMessageConnection, AiMessageEdge,
    AiMessageView, AiMutationRoot, AiQueryRoot, AiScopeInput, AiSessionActivity,
    AiSessionActivitySnapshot, AiSessionActivityState, AiSessionConnection, AiSessionEdge,
    AiSessionEventPage, AiSessionEventView, AiSessionService, AiSessionTitleActor, AiSessionView,
    CreateAiSessionInput, RenameAiSessionInput, SendAiMessageInput, SendAiMessagePayload,
};
pub use skills::{
    AiResolvedSkill, AiSkillAccessPolicy, AiSkillAction, AiSkillActivationInput,
    AiSkillBudgetInput, AiSkillCatalogService, AiSkillClassificationInput, AiSkillMaturityInput,
    AiSkillMutationRoot, AiSkillProviderCapabilitiesInput, AiSkillQueryRoot,
    AiSkillUiIntentBindingInput, AiSkillUiIntentBindingView, AiSkillVersionView, AiSkillView,
    PublishAiSkillVersionInput, SetAiSkillEnabledInput, UpsertAiSkillInput,
};
pub use subscription_waits::{
    AiReplayableSubscriptionEvent, AiReplayableSubscriptionOpenRequest,
    AiReplayableSubscriptionSource, AiReplayableSubscriptionSourceDescriptor,
    AiReplayableSubscriptionSourceItem, AiReplayableSubscriptionSourceRegistry,
    AiReplayableSubscriptionStream, AiSubscriptionReplayPosition, AiSubscriptionSourceError,
};
pub use subscriptions::{
    AiSessionEventEnvelope, AiSessionEventStream, AiSessionStreamClose, AiSessionWakeup,
    AiSubscriptionRoot, AiSubscriptionService,
};
pub use telemetry::{
    AI_OPERATIONAL_TELEMETRY_SCHEMA_VERSION, AiOperationalTelemetry, AiOperationalTelemetryEvent,
    AiOperationalTelemetrySink, AiProviderCallTelemetry, AiProviderTelemetryPhase,
    AiRestorePlanTelemetry, AiRestoreReadinessTelemetry, AiRetentionTelemetry,
    AiRunRecoveryTelemetry, AiRunTransitionTelemetry, AiTelemetryOperationId, AiTelemetryOutcome,
    AiToolCallTelemetry, AiToolTelemetryPhase, NoopAiOperationalTelemetrySink,
};
pub use tool_media::{
    AiResolvedToolImage, AiToolImageReference, AiToolMediaResourceId,
    AiToolResultDisclosureContext, AiToolResultDisclosurePurpose, AiToolResultEgressBoundary,
    AiToolResultMediaResolver,
};
pub use tool_result_preview::{
    AiToolCallResultPreviewInput, AiToolCallResultPreviewService, AiToolCallResultPreviewView,
    AiToolResultPreviewAuthorizer,
};
pub use tools::{
    AiGeneratedGraphqlAuthorizationPolicy, AiGeneratedGraphqlTargetPolicyBinding,
    AiGeneratedGraphqlTargetPolicySet, AiToolAuthorizationDecision, AiToolAuthorizationPolicy,
    AiToolCatalog, AiToolPolicyBinding, AiToolPolicySet, DenyAllAiToolAuthorizationPolicy,
};
pub use ui_intents::{
    AiPersistedUiIntent, AiUiIntentCatalog, AiUiIntentDeliveryService, AiUiIntentDraft,
    AiUiIntentTypeBinding, AiUiIntentTypeDescriptor, AiUiIntentTypeId, ValidatedAiUiIntent,
};
pub(crate) use usage::resolve_usage;
pub use usage::{
    AiUsageAccessPolicy, AiUsageConnection, AiUsageEdge, AiUsageFilter, AiUsageFilterInput,
    AiUsageQueryRoot, AiUsageReadAccess, AiUsageService, AiUsageView,
};
pub use usage_rollup::{
    AiExternalUsageIngestionOutcome, AiExternalUsageIngestionRequest,
    AiExternalUsageIngestionService, AiExternalUsageRecordInput, AiUsageDetailConnection,
    AiUsageDetailEdge, AiUsageDetailFilter, AiUsageDetailFilterInput, AiUsageDetailView,
    AiUsageRecordSource, AiUsageRollupBucketView, AiUsageRollupDimension, AiUsageRollupQuery,
    AiUsageRollupQueryInput, AiUsageRollupQueryRoot, AiUsageRollupService, AiUsageRollupTotalsView,
    AiUsageRollupView, AiUsageSourceFilter, AiUsageTimeBucket, DEFAULT_AI_USAGE_ROLLUP_BUCKETS,
    MAX_AI_EXTERNAL_SESSION_ID_BYTES, MAX_AI_EXTERNAL_USAGE_INGEST_BATCH,
    MAX_AI_USAGE_DEDUPE_KEY_BYTES, MAX_AI_USAGE_ROLLUP_BUCKETS, MAX_AI_USAGE_TIMESTAMP_SECONDS,
    MAX_AI_USAGE_TIMEZONE_BYTES, MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS,
};

/// Common imports for host integrations.
pub mod prelude {
    pub use crate::ai_scope_key;
    pub use crate::{
        AiAccessPolicy, AiAgentRuleResolution, AiApprovalAccessPolicy, AiApprovalBinding,
        AiAttachmentAcceptancePolicy, AiAttachmentCleanupReport, AiAttachmentCleanupService,
        AiAttachmentScanner, AiAttachmentService, AiAttachmentUploadService,
        AiBrowserResultPreviewPolicy, AiBudgetReservation, AiBudgetService,
        AiContentProtectionPolicy, AiDataSourceRef, AiDisclosureSchema, AiEgressDecision,
        AiEgressDecisionAudit, AiEgressManifest, AiEgressPolicy, AiError,
        AiExternalUsageIngestionService, AiHarnessAccountService,
        AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction, AiHarnessDiscoveryService,
        AiHarnessDriverKind, AiHarnessInstanceId, AiHarnessInstanceLockRegistry,
        AiHarnessMaintenanceService, AiHarnessModelCatalogService, AiHarnessMutationRoot,
        AiHarnessQueryRoot, AiHarnessQuotaService, AiHarnessUsageAccess, AiInboxPruningService,
        AiInboxService, AiLiveDeltaCoalescerLimits, AiOperationalTelemetry,
        AiOperationalTelemetryEvent, AiOperationalTelemetrySink, AiPricingCatalogService,
        AiPricingQuoteService, AiProposalAccessPolicy, AiProposalCatalog, AiProposalTypeDescriptor,
        AiProvider, AiProviderAttachmentRequest, AiProviderAttachmentResolver,
        AiProviderFileDeletionRequest, AiProviderFileDeletionService,
        AiRemoteAuthenticatedGraphqlAdapter, AiRemoteGraphqlAuthority,
        AiRemoteGraphqlAuthorityIssuer, AiRemoteGraphqlCapabilityBinding,
        AiRemoteGraphqlCapabilityKind, AiRemoteGraphqlDelegationRequest,
        AiRemoteGraphqlExecutionLimits, AiRemoteGraphqlTransport, AiResolvedProviderAttachment,
        AiRuleAccessPolicy, AiRuleDeploymentLimits, AiRuleHierarchyResolver, AiRulePolicyService,
        AiRuleRunUsage, AiRunCancellationHub, AiRunCancellationService, AiRuntime,
        AiRuntimeBuilder, AiScope, AiSecretStore, AiSessionRetentionService,
        AiSessionSnoozeWakeupService, AiSessionTitleWorkService, AiSessionTriageService,
        AiSkillAccessPolicy, AiSkillCatalogService, AiToolAuthorizationPolicy,
        AiToolCallResultPreviewService, AiToolCatalog, AiToolDescriptor,
        AiToolResultPreviewAuthorizer, AiUiIntentCatalog, AiUiIntentTypeDescriptor,
        AiUsageAccessPolicy, AiUsageRollupQueryRoot, AiUsageRollupService, AiUsageService,
        DataClassification, SecretRef, ToolMaturity,
    };
    pub use crate::{
        AiAdoptedAutomaticMutationBatch, AiAdoptedClassifiedMutationBatch,
        AiAdoptedReadOnlyToolBatch, AiAdoptedSupervisedProviderTurn, AiAdoptedSupervisedToolBatch,
        AiAgentCheckpointAdopter, AiAgentCheckpointWriter, AiAgentProviderOutputWriter,
        AiAgentProviderTurnExecutor, AiAgentRuleResolver, AiAgentRunControl,
        AiAgentSupervisedApprovalStager, AiAgentSupervisedCheckpointControl,
        AiAgentSupervisedResumeExecutor, AiApplicationToolCallLimits, AiApprovalServiceLimits,
        AiApprovalWaitPolicyContext, AiApprovalWaitPolicyDecision,
        AiApprovalWaitReconciliationLimits, AiApprovalWaitReconciliationPolicy,
        AiApprovalWaitReconciliationReport, AiApprovedRunClaim, AiAttachmentCleanupLimits,
        AiAttachmentServiceLimits, AiBackupRestorePreflight, AiBackupRestorePreflightDecision,
        AiBackupRestorePreflightError, AiBackupSchemaModuleIdentity, AiBudgetServiceLimits,
        AiCanonicalActionPreviewBuilder, AiConsequentialToolCallOutcome, AiContextCompactionLimits,
        AiContextSourceMessage, AiCoordinatorCheckpointLimits, AiCurrentRuleResolverLimits,
        AiGuardedRestoreError, AiInboxPruningLimits, AiLiveDeltaPersistenceContext,
        AiLiveDeltaPersistenceLimits, AiLiveDeltaSink, AiLoadedContextCheckpoint,
        AiPersistedContextCheckpoint, AiPreparedContextCompaction, AiProposalServiceLimits,
        AiProtectedSupervisedToolBatch, AiProviderAttachmentResolutionLimits,
        AiProviderCallExecutor, AiProviderCallLimits, AiProviderOutputLimits,
        AiProviderUsageAccounting, AiReadOnlyAgentCoordinator, AiReadOnlyAgentCoordinatorLimits,
        AiReadOnlyAgentTurnPlan, AiReadOnlyAgentTurnPlanner, AiRequestedConsequentialToolCall,
        AiRestoreAttachmentMetadataAuditLimits, AiRestoreCollectorLimits,
        AiRestorePolicyAuditLimits, AiRunCancellationLimits, AiRunServiceLimits,
        AiSessionRetentionLimits, AiSessionSnoozeWakeupReport, AiSessionTitleWorkLimits,
        AiSessionTriageLimits, AiSupervisedAgentCoordinator, AiSupervisedAgentCoordinatorLimits,
        AiSupervisedAgentRunOutcome, AiSupervisedAgentTurnPlan, AiSupervisedAgentTurnPlanner,
        AiSupervisedApprovalWait, AiSupervisedResumeOutcome, AiUiIntentDeliveryLimits,
        AiUiIntentDeliveryService, AiUsageRollupLimits, DeploymentAiCurrentRuleResolver,
        OrmAiApplicationToolCallService, OrmAiApprovalService,
        OrmAiApprovalWaitReconciliationService, OrmAiAttachmentService, OrmAiBudgetService,
        OrmAiConsequentialToolCallService, OrmAiContextCompactionService,
        OrmAiCoordinatorCheckpointService, OrmAiCurrentRuleResolver, OrmAiEgressDecisionAudit,
        OrmAiExternalUsageIngestionService, OrmAiInboxPruningService, OrmAiInboxService,
        OrmAiLiveDeltaService, OrmAiPricingService, OrmAiProposalService,
        OrmAiProviderOutputService, OrmAiRestoreFactCollector, OrmAiRulePolicyService,
        OrmAiRunCancellationService, OrmAiRunService, OrmAiSessionRetentionService,
        OrmAiSessionTitleWorkService, OrmAiSessionTriageService, OrmAiSkillCatalogService,
        OrmAiSupervisedResumeService, OrmAiToolCallResultPreviewService,
        OrmAiUiIntentDeliveryService, OrmAiUsageRollupService, OrmAiUsageService,
    };
    #[cfg(feature = "provider-openai-core")]
    pub use crate::{
        AiOpenAiBackgroundReconciliationClaim, AiOpenAiBackgroundReconciliationLimits,
        AiOpenAiBackgroundReconciliationWindows, AiOpenAiBackgroundRetrievalAttempt,
        AiOpenAiBackgroundRetrievalFailure, AiOpenAiBackgroundRetrievalLimits,
        AiOpenAiBackgroundRetrievalObservation, AiOpenAiBackgroundRetrievalRoute,
        AiOpenAiBackgroundSubmission, AiOpenAiBackgroundTerminalOutcome,
        AiProviderWebhookReceiptOutcome, AiTrustedWorkerEntityFallback,
        OrmAiOpenAiBackgroundReconciliationService, OrmAiOpenAiBackgroundRetrievalService,
        OrmAiOpenAiBackgroundSubmissionService, OrmAiOpenAiBackgroundTerminalService,
        OrmAiProviderWebhookReceiptService, ProviderBackgroundStatus, ProviderBackgroundUsage,
    };
    #[cfg(feature = "provider-openai-core")]
    pub use crate::{
        OpenAiVerifiedWebhookEvent, OpenAiWebhookEventKind, OpenAiWebhookHeaders,
        OpenAiWebhookVerifier, OpenAiWebhookVerifierLimits,
    };
    pub use agql_auth::{CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
}
