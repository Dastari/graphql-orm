//! Protected fenced checkpoints for replay-safe coordinator phases.

mod adoption;
mod native;
mod payloads;
mod persist;
mod service;
mod stateless_replay;
mod supervised_adopt;
mod supervised_persist;
mod supervised_turn;
mod tool_batch_adopt;
mod tool_media;
mod types;
mod validation;

pub use service::OrmAiCoordinatorCheckpointService;
pub use types::{
    AiAdoptedSupervisedProviderTurn, AiAdoptedSupervisedToolBatch, AiCoordinatorCheckpointLimits,
    AiProtectedSupervisedToolBatch,
};

// Module-private bindings retained for untouched sibling submodules (`native`, `tool_media`)
// that import from `super`.
use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::orm_support::map_orm;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiEgressEventRecord,
    AiNativeApprovalCandidateRecord, AiRunCheckpointRecord, AiRunStepRecord, AiSessionRecord,
    AiToolCallRecord,
};
use crate::{
    AiAgentContinuation, AiApprovalRule, AiContentProtectionPolicy, AiEgressManifest, AiError,
    AiPersistedApplicationToolCall, AiProviderCallResult, AiResolvedRuleSet, AiRuleRunUsage,
    AiRunLease, AiScope, AiToolResultEgressRoute, ContentProtectionContext, ModelInputBlock,
    ToolMaturity,
};
use payloads::{ProviderResultSnapshot, ProviderToolSnapshot, ToolResultSnapshot};
use validation::{
    canonical_json_hash, checkpoint_budget_matches, classification_value, enforce_size,
    principal_reference_kind, valid_reference, validate_session_binding,
};
