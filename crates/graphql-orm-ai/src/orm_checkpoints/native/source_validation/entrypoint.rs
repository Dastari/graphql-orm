//! Entrypoint and shared validation context for native approval source checkpoints.

use uuid::Uuid;

use super::super::types::{NativeApprovalSource, NativeOutcomeSnapshot, ValidatedNativeSource};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::persistence::AiRunStepRecord;
use crate::{AiContentProtectionPolicy, AiError, AiRunLease};

pub(super) struct NativeSourceValidationContext<'a> {
    pub(super) lease: &'a AiRunLease,
    pub(super) source: &'a NativeApprovalSource,
    pub(super) policy: &'a AiContentProtectionPolicy,
    pub(super) candidate_state: &'a str,
    pub(super) source_checkpoint: Option<Uuid>,
    pub(super) completed: bool,
}

pub(super) struct NativeOutcomeInputs<'a> {
    pub(super) index: usize,
    pub(super) outcome: &'a NativeOutcomeSnapshot,
    pub(super) output: &'a serde_json::Value,
    pub(super) step: &'a AiRunStepRecord,
}

impl OrmAiCoordinatorCheckpointService {
    pub(in crate::orm_checkpoints::native) async fn validate_native_source(
        &self,
        lease: &AiRunLease,
        source: &NativeApprovalSource,
        policy: &AiContentProtectionPolicy,
        candidate_state: &str,
        source_checkpoint: Option<Uuid>,
        completed: bool,
    ) -> Result<ValidatedNativeSource, AiError> {
        let ctx = NativeSourceValidationContext {
            lease,
            source,
            policy,
            candidate_state,
            source_checkpoint,
            completed,
        };
        let provider = self.validate_native_source_envelope(&ctx).await?;
        let (candidate, preparation, rules) = self
            .validate_native_source_candidate(&ctx, &provider)
            .await?;
        let ordinary_tools = self
            .validate_native_source_outcomes(&ctx, &provider, &candidate, &preparation, &rules)
            .await?;
        Ok(ValidatedNativeSource {
            provider,
            candidate,
            preparation,
            ordinary_tools,
        })
    }
}
