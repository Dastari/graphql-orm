use serde::{Deserialize, Serialize};

const REQUIRED_RESTORE_AUDITS: [AiRestoreAuditKind; 19] = [
    AiRestoreAuditKind::RunRecoveryClassification,
    AiRestoreAuditKind::ApprovalRevalidationCandidates,
    AiRestoreAuditKind::EgressConsentRevalidationCandidates,
    AiRestoreAuditKind::EncryptionKeys,
    AiRestoreAuditKind::AttachmentMetadataGraph,
    AiRestoreAuditKind::AttachmentObjectBytes,
    AiRestoreAuditKind::UsageFacts,
    AiRestoreAuditKind::BudgetPolicies,
    AiRestoreAuditKind::PricingPolicies,
    AiRestoreAuditKind::SkillCatalog,
    AiRestoreAuditKind::RulePolicies,
    AiRestoreAuditKind::CoordinatorCheckpoints,
    AiRestoreAuditKind::ContextCheckpoints,
    AiRestoreAuditKind::ProviderWebhookReceipts,
    AiRestoreAuditKind::ProviderBackgroundSubmissions,
    AiRestoreAuditKind::ProviderSessionBindings,
    AiRestoreAuditKind::UiIntentEvents,
    AiRestoreAuditKind::SessionRetention,
    AiRestoreAuditKind::StreamContinuity,
];

/// Durable audit categories required before an applied restore may open the
/// runtime.
///
/// The database collector reports every category explicitly. A category that
/// is absent, truncated, or not yet implemented is never interpreted as a
/// successful zero-count audit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AiRestoreAuditKind {
    /// Conservative durable run recovery candidate classification.
    RunRecoveryClassification,
    /// Pending or reusable approval revalidation candidate discovery.
    ApprovalRevalidationCandidates,
    /// Non-revoked egress-consent revalidation candidate discovery.
    EgressConsentRevalidationCandidates,
    /// Deployment encryption-key availability.
    EncryptionKeys,
    /// Local attachment/derived-artifact metadata and parent-graph integrity.
    AttachmentMetadataGraph,
    /// Verified-manifest and restored-target attachment object-byte integrity.
    AttachmentObjectBytes,
    /// Usage-ledger integrity.
    UsageFacts,
    /// Budget-policy integrity.
    BudgetPolicies,
    /// Immutable pricing-catalog integrity.
    PricingPolicies,
    /// Skill identity, version, and protected-content integrity.
    SkillCatalog,
    /// Hierarchical rule-policy integrity.
    RulePolicies,
    /// Coordinator-checkpoint integrity.
    CoordinatorCheckpoints,
    /// Context-compaction checkpoint integrity.
    ContextCheckpoints,
    /// Provider webhook receipt integrity.
    ProviderWebhookReceipts,
    /// Provider background-submission integrity.
    ProviderBackgroundSubmissions,
    /// Protected provider-session binding absence before portable restore.
    ProviderSessionBindings,
    /// UI-intent event integrity.
    UiIntentEvents,
    /// Session-retention and tombstone integrity.
    SessionRetention,
    /// Stream sequence uniqueness and represented-gap integrity.
    StreamContinuity,
}

impl AiRestoreAuditKind {
    /// Every audit category required by the current restore contract.
    pub const fn required() -> &'static [Self] {
        &REQUIRED_RESTORE_AUDITS
    }

    /// Stable content-free audit identifier used in restore issues.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunRecoveryClassification => "run_recovery_classification",
            Self::ApprovalRevalidationCandidates => "approval_revalidation_candidates",
            Self::EgressConsentRevalidationCandidates => "egress_consent_revalidation_candidates",
            Self::EncryptionKeys => "encryption_keys",
            Self::AttachmentMetadataGraph => "attachment_metadata_graph",
            Self::AttachmentObjectBytes => "attachment_object_bytes",
            Self::UsageFacts => "usage_facts",
            Self::BudgetPolicies => "budget_policies",
            Self::PricingPolicies => "pricing_policies",
            Self::SkillCatalog => "skill_catalog",
            Self::RulePolicies => "rule_policies",
            Self::CoordinatorCheckpoints => "coordinator_checkpoints",
            Self::ContextCheckpoints => "context_checkpoints",
            Self::ProviderWebhookReceipts => "provider_webhook_receipts",
            Self::ProviderBackgroundSubmissions => "provider_background_submissions",
            Self::ProviderSessionBindings => "provider_session_bindings",
            Self::UiIntentEvents => "ui_intent_events",
            Self::SessionRetention => "session_retention",
            Self::StreamContinuity => "stream_continuity",
        }
    }
}

/// Completeness of one database-derived restore audit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status")]
#[non_exhaustive]
pub enum AiRestoreAuditStatus {
    /// The category's declared bounded collection/audit scope completed over
    /// the entire required row set.
    Complete,
    /// This collector version does not yet implement the audit.
    NotImplemented,
    /// The configured bound was reached before the audit could complete.
    LimitExceeded,
    /// Rows were read, but one or more failed structural validation.
    Invalid {
        /// Number of structurally invalid rows observed within the bound.
        count: u64,
    },
}

impl AiRestoreAuditStatus {
    /// Returns whether the category was completely audited.
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }
}
