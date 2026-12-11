//! AI schema-module registration, constants, and restore hooks.

use std::sync::OnceLock;

use graphql_orm::graphql::orm::{
    Entity, EntityMetadata, OrmSchemaModule, SchemaModuleDescriptor, SchemaModuleRestoreHook,
    SchemaModuleRestorePhase,
};

use super::{
    AiApprovalRecord, AiAttachmentArtifactRecord, AiAttachmentRecord, AiAuditEventRecord,
    AiBudgetCounterRecord, AiBudgetPolicyRecord, AiBudgetReservationRecord,
    AiContentProtectionPolicyRecord, AiContextCheckpointRecord, AiEgressConsentRecord,
    AiEgressEventRecord, AiEgressPolicyRecord, AiExternalUsageEntryRecord, AiInboxEventRecord,
    AiInboxStreamRecord, AiMessageBlockRecord, AiMessageRecord, AiModelRouteRecord,
    AiNativeApprovalCandidateRecord, AiPricingPolicyRecord, AiProposalItemRecord, AiProposalRecord,
    AiProviderBackgroundSubmissionRecord, AiProviderProfileRecord, AiProviderWebhookReceiptRecord,
    AiRetentionPolicyRecord, AiRunAttemptOutcomeRecord, AiRunAttemptRecord,
    AiRunCancellationRequestRecord, AiRunCheckpointRecord, AiRunFailureDispositionRecord,
    AiRunRecord, AiRunStepRecord, AiRuntimeRecoveryRecord, AiScopePolicyRecord,
    AiSecretCleanupRecord, AiSessionEventRecord, AiSessionParticipantRecord, AiSessionRecord,
    AiSessionTitleMutationRecord, AiSessionTitleWorkRecord, AiSessionTriageRecord,
    AiSessionVisitRecord, AiSkillRecord, AiSkillVersionRecord, AiStoredProviderResponseRecord,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaiterRecord, AiToolCallRecord,
    AiToolPolicyRecord, AiToolResultSourceRecord, AiUsageEntryRecord,
};

/// Stable schema module ID.
pub const AI_SCHEMA_MODULE_ID: &str = "com.dastari.graphql-orm-ai";
/// Current AI schema module version.
pub const AI_SCHEMA_MODULE_VERSION: &str = "0.92.0";
/// Reserved table namespace.
pub const AI_TABLE_NAMESPACE: &str = "graphql_orm_ai_";

static AI_SCHEMA_DESCRIPTOR: SchemaModuleDescriptor = SchemaModuleDescriptor::new(
    AI_SCHEMA_MODULE_ID,
    AI_SCHEMA_MODULE_VERSION,
    AI_TABLE_NAMESPACE,
);

static AI_RESTORE_HOOKS: [SchemaModuleRestoreHook; 4] = [
    SchemaModuleRestoreHook {
        hook_id: "ai-restore-preflight",
        phase: SchemaModuleRestorePhase::Preflight,
    },
    SchemaModuleRestoreHook {
        hook_id: "ai-runtime-reconcile",
        phase: SchemaModuleRestorePhase::Reconcile,
    },
    SchemaModuleRestoreHook {
        hook_id: "ai-runtime-validate",
        phase: SchemaModuleRestorePhase::Validate,
    },
    SchemaModuleRestoreHook {
        hook_id: "ai-runtime-readiness",
        phase: SchemaModuleRestorePhase::Readiness,
    },
];

/// AI-owned migration/backup/restore module.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiSchemaModule;

impl OrmSchemaModule for AiSchemaModule {
    fn descriptor(&self) -> &SchemaModuleDescriptor {
        &AI_SCHEMA_DESCRIPTOR
    }

    fn entities(&self) -> &[&'static EntityMetadata] {
        static ENTITIES: OnceLock<Vec<&'static EntityMetadata>> = OnceLock::new();
        ENTITIES.get_or_init(|| {
            vec![
                AiScopePolicyRecord::metadata(),
                AiProviderProfileRecord::metadata(),
                AiModelRouteRecord::metadata(),
                AiContentProtectionPolicyRecord::metadata(),
                AiEgressPolicyRecord::metadata(),
                AiEgressConsentRecord::metadata(),
                AiToolPolicyRecord::metadata(),
                AiRetentionPolicyRecord::metadata(),
                AiBudgetPolicyRecord::metadata(),
                AiPricingPolicyRecord::metadata(),
                AiBudgetCounterRecord::metadata(),
                AiBudgetReservationRecord::metadata(),
                AiSessionRecord::metadata(),
                AiSessionTitleMutationRecord::metadata(),
                AiSessionTitleWorkRecord::metadata(),
                AiSessionParticipantRecord::metadata(),
                AiSessionTriageRecord::metadata(),
                AiSessionVisitRecord::metadata(),
                AiSessionEventRecord::metadata(),
                AiInboxStreamRecord::metadata(),
                AiInboxEventRecord::metadata(),
                AiMessageRecord::metadata(),
                AiMessageBlockRecord::metadata(),
                AiAttachmentRecord::metadata(),
                AiAttachmentArtifactRecord::metadata(),
                AiRunRecord::metadata(),
                AiRunCancellationRequestRecord::metadata(),
                AiRunFailureDispositionRecord::metadata(),
                AiSubscriptionWaiterRecord::metadata(),
                AiSubscriptionWaitAdoptionRecord::metadata(),
                AiRunAttemptRecord::metadata(),
                AiRunAttemptOutcomeRecord::metadata(),
                AiRunStepRecord::metadata(),
                AiRunCheckpointRecord::metadata(),
                AiToolCallRecord::metadata(),
                AiToolResultSourceRecord::metadata(),
                AiNativeApprovalCandidateRecord::metadata(),
                AiApprovalRecord::metadata(),
                AiProposalRecord::metadata(),
                AiProposalItemRecord::metadata(),
                AiContextCheckpointRecord::metadata(),
                AiSkillRecord::metadata(),
                AiSkillVersionRecord::metadata(),
                AiUsageEntryRecord::metadata(),
                AiExternalUsageEntryRecord::metadata(),
                AiProviderBackgroundSubmissionRecord::metadata(),
                crate::orm_provider_session::AiProviderSessionBindingRecord::metadata(),
                AiProviderWebhookReceiptRecord::metadata(),
                AiAuditEventRecord::metadata(),
                AiSecretCleanupRecord::metadata(),
                AiStoredProviderResponseRecord::metadata(),
                AiEgressEventRecord::metadata(),
                AiRuntimeRecoveryRecord::metadata(),
            ]
        })
    }

    fn restore_hooks(&self) -> &[SchemaModuleRestoreHook] {
        &AI_RESTORE_HOOKS
    }
}
