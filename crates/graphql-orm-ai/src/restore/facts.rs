use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{AiRestoreAuditKind, AiRestoreAuditStatus};
use crate::{AiRunId, AiRunState};

/// External side-effect certainty captured for an interrupted run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiExternalEffectState {
    /// No external call/tool could have occurred.
    None,
    /// Interrupted work is proven idempotent under a stable key.
    ProvenIdempotent,
    /// A non-idempotent or unknown external effect may have occurred.
    Uncertain,
    /// External effect is confirmed and must not be repeated automatically.
    Confirmed,
}

/// Coordinator-checkpoint evidence captured by a trusted snapshot adapter.
///
/// This classification is not itself replay authority. The restored runtime
/// must still reopen the exact protected checkpoint under current authority
/// and consume it through the new run fence before provider transport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiRestoredCoordinatorCheckpoint {
    /// No complete adoptable tool-batch checkpoint is linked.
    #[default]
    None,
    /// A validated completed read-only tool batch is linked.
    ReadOnlyToolBatch,
    /// A validated approval-bound completed supervised tool batch is linked.
    SupervisedToolBatch,
}

/// Restored run facts needed for reconciliation; payloads are intentionally
/// absent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRestoredRun {
    /// Run ID.
    pub run_id: AiRunId,
    /// State captured in the backup.
    pub state: AiRunState,
    /// External-effect certainty.
    pub external_effect: AiExternalEffectState,
    /// Trusted classification of the exact linked coordinator checkpoint.
    #[serde(default)]
    pub coordinator_checkpoint: AiRestoredCoordinatorCheckpoint,
    /// Whether a provider continuation reference exists.
    pub has_provider_continuation: bool,
    /// Whether a provider file reference exists.
    pub has_provider_file: bool,
}

/// Preflight facts for one restored snapshot.
///
/// Decoding is strict: every count must be present and unknown fields are
/// rejected, so an absent or misspelled audit can never read as a zero.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiRestoreSnapshotFacts {
    /// Backup module fingerprint.
    pub module_fingerprint: String,
    /// Required encryption key versions missing from the deployment.
    pub missing_key_versions: Vec<String>,
    /// Runs requiring reconciliation.
    pub runs: Vec<AiRestoredRun>,
    /// Number of pending, approved, or resume-claimed unconsumed approvals to
    /// expire/revalidate.
    pub pending_approval_count: u64,
    /// Number of pending egress consents to expire/revalidate.
    pub pending_egress_consent_count: u64,
    /// Attachment, artifact, parent, or lifecycle metadata rows that fail the
    /// database-only graph audit.
    pub invalid_attachment_metadata_count: u64,
    /// Local attachment/artifact objects that fail verified-manifest and
    /// restored-target byte-count/SHA-256 validation.
    pub invalid_attachment_object_count: u64,
    /// Usage facts that fail reservation, scope, principal, provider, or
    /// non-negative/cached-subset integrity validation.
    pub invalid_usage_fact_count: u64,
    /// Budget policies with invalid scope keys, principal pairs, intervals, or
    /// ceilings.
    pub invalid_budget_policy_count: u64,
    /// Immutable pricing versions with invalid unique references, scope/route
    /// bindings, rates, or creator audit linkage.
    pub invalid_pricing_policy_count: u64,
    /// Skill identities/current versions with invalid scope, publication,
    /// protected content, strict policy format, provenance, or checksum.
    pub invalid_skill_catalog_count: u64,
    /// Hierarchical rule layers with invalid deterministic scope identity,
    /// strict format, checksum, deployment ceiling, or lineage semantics.
    pub invalid_rule_policy_count: u64,
    /// Protected coordinator checkpoints with invalid v2 rule fingerprint,
    /// cumulative usage, scope, fence, or current-lineage binding.
    pub invalid_coordinator_checkpoint_count: u64,
    /// Context-summary checkpoints with invalid exact prefix coverage, source
    /// hash/provenance, parent lineage, protection envelope, provider/budget
    /// evidence, or retention invalidation state.
    pub invalid_context_checkpoint_count: u64,
    /// Provider webhook receipts with invalid deterministic identity,
    /// provider/profile/event/response binding, signature fact, lifecycle
    /// state, exact submission/run/attempt terminal linkage, or creation and
    /// reconciliation audit linkage.
    pub invalid_provider_webhook_receipt_count: u64,
    /// Provider background submissions with invalid deterministic identity,
    /// run/attempt/fence/profile/request/budget/egress/response binding,
    /// lifecycle state, terminal outcome/usage/output/checkpoint/event/receipt
    /// graph, or preparation/acceptance/reconciliation audit linkage.
    pub invalid_provider_background_submission_count: u64,
    /// Durable provider-session bindings present in a restored snapshot.
    ///
    /// Portable restore support is deliberately fail-closed in this release:
    /// opaque cursors are backup-redacted and their loss is not provider
    /// absence proof. Deployments must drain/delete bindings before backup.
    pub invalid_provider_session_binding_count: u64,
    /// UI-intent session/inbox event pairs with invalid protected payloads,
    /// source/binding evidence, owner/scope linkage, or committed budget proof.
    pub invalid_ui_intent_event_count: u64,
    /// Message-content tombstones, retained block rows, or expected
    /// retention-gap classifications that fail the current purge contract.
    pub invalid_session_retention_count: u64,
    /// Duplicate durable stream sequence count.
    pub duplicate_stream_sequence_count: u64,
    /// Retention/known stream gap count.
    pub stream_gap_count: u64,
}

/// Database-derived restore facts and explicit audit-completeness evidence.
///
/// Fields are private so a host cannot silently replace an unimplemented or
/// truncated audit with a successful zero count. This value is planning input;
/// it does not prove that repairs were applied and cannot open runtime
/// readiness by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiCollectedRestoreFacts {
    facts: AiRestoreSnapshotFacts,
    audit_statuses: BTreeMap<AiRestoreAuditKind, AiRestoreAuditStatus>,
    source_rows_digest: String,
    digest: String,
}

impl AiCollectedRestoreFacts {
    pub(crate) fn new(
        facts: AiRestoreSnapshotFacts,
        audit_statuses: BTreeMap<AiRestoreAuditKind, AiRestoreAuditStatus>,
        source_rows_digest: String,
    ) -> Result<Self, crate::AiError> {
        let encoded = serde_json::to_vec(&(&facts, &audit_statuses, &source_rows_digest))
            .map_err(|_| crate::AiError::PersistenceFailed)?;
        Ok(Self {
            facts,
            audit_statuses,
            source_rows_digest,
            digest: hex::encode(Sha256::digest(encoded)),
        })
    }

    /// Returns the redacted facts collected from the database.
    pub(crate) fn facts(&self) -> &AiRestoreSnapshotFacts {
        &self.facts
    }

    /// Number of run recovery candidates collected from the database.
    pub fn run_count(&self) -> usize {
        self.facts.runs.len()
    }

    /// Number of approval rows requiring restore-time revalidation.
    pub const fn pending_approval_count(&self) -> u64 {
        self.facts.pending_approval_count
    }

    /// Number of egress-consent rows requiring restore-time revalidation.
    pub const fn pending_egress_consent_count(&self) -> u64 {
        self.facts.pending_egress_consent_count
    }

    /// Returns explicit status for every required audit category.
    pub fn audit_statuses(&self) -> &BTreeMap<AiRestoreAuditKind, AiRestoreAuditStatus> {
        &self.audit_statuses
    }

    /// Stable content-free digest of the accepted row identities, CAS
    /// versions, and classification evidence.
    ///
    /// A category that exceeded its bound contributes no partial evidence;
    /// its explicit [`AiRestoreAuditStatus::LimitExceeded`] remains fatal.
    pub fn source_rows_digest(&self) -> &str {
        &self.source_rows_digest
    }

    /// Stable SHA-256 digest of the collected facts and audit statuses.
    pub fn digest(&self) -> &str {
        &self.digest
    }
}
