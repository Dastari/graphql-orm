//! Internal types and lifecycle state mappings for tool-call start transactions.

use uuid::Uuid;

use super::super::super::prepared::PreparedToolLifecycleEvent;
use crate::AiToolCallId;
use crate::orm_native_approvals::PreparedNativeApprovalReceipt;

#[derive(Clone)]
pub(in super::super) struct NativeBlockedCall {
    pub(in super::super) candidate_id: AiToolCallId,
    pub(in super::super) receipt: PreparedNativeApprovalReceipt,
    pub(in super::super) disclosure_schema_fingerprint: String,
}

#[derive(Clone, Copy)]
pub(super) struct StartLifecycleStates {
    pub(super) lifecycle_kind: &'static str,
    pub(super) call_state: &'static str,
    pub(super) step_state: &'static str,
}

impl StartLifecycleStates {
    pub(super) fn resolve(has_native: bool, has_blocked: bool) -> Self {
        let lifecycle_kind = if has_blocked {
            "native_tool_control"
        } else if has_native {
            "native_approval_prepared"
        } else {
            "application_tool_started"
        };
        let call_state = if has_blocked {
            "control_blocked"
        } else if has_native {
            "approval_prepared"
        } else {
            "executing"
        };
        let step_state = if has_blocked {
            "control_blocked"
        } else if has_native {
            "approval_prepared"
        } else {
            "running"
        };
        Self {
            lifecycle_kind,
            call_state,
            step_state,
        }
    }
}

pub(super) struct StartedEventContext {
    pub(super) call_id: Uuid,
    pub(super) correlation_id: String,
    pub(super) started_event: Option<PreparedToolLifecycleEvent>,
    pub(super) expected_owner_principal_kind: String,
    pub(super) expected_owner_subject: String,
    pub(super) expected_scope_kind: String,
    pub(super) expected_scope_id: String,
    pub(super) expected_tenant_id: Option<String>,
}
