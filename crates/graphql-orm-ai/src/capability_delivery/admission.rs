//! Brokered static-tool and generated-mutation admission rules.

use crate::{
    AiApprovalRule, AiCapabilityIndexEntry, AiCapabilityKind, AiToolRisk, DataClassification,
};

/// Whether index metadata admits a reviewed static tool to the fixed broker.
/// The registered descriptor is checked again before describe and execute.
/// The reviewed classification a generated mutation is admitted at: an
/// approval-required mutation is a one-shot supervised write and an
/// automatic one an approval-free autonomous write. A prohibited mutation,
/// or any other approval rule, has none.
pub(crate) fn brokered_mutation_binding(
    approval: AiApprovalRule,
) -> Option<(crate::ToolMaturity, AiApprovalRule)> {
    match approval {
        AiApprovalRule::OneShot => Some((
            crate::ToolMaturity::SupervisedWrite,
            AiApprovalRule::OneShot,
        )),
        AiApprovalRule::None => Some((crate::ToolMaturity::AutonomousWrite, AiApprovalRule::None)),
        _ => None,
    }
}

pub(super) fn brokerable_static_entry(entry: &AiCapabilityIndexEntry) -> bool {
    entry.kind == AiCapabilityKind::ReviewedStatic
        && entry.risk == AiToolRisk::ReadOnly
        && entry.approval == AiApprovalRule::None
        && entry.result_classification < DataClassification::Restricted
}
