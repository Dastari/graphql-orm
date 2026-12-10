//! Internal execution outcome payloads, unapproved tool modes, and test fault hooks.

use crate::{AiSourceTrust, DataClassification};

use super::outcomes::AiApplicationToolCallState;

pub(in crate::orm_tools) struct ToolExecutionOutcome {
    pub(in crate::orm_tools) state: AiApplicationToolCallState,
    pub(in crate::orm_tools) model_output: serde_json::Value,
    pub(in crate::orm_tools) classification: DataClassification,
    pub(in crate::orm_tools) source_trust: AiSourceTrust,
    pub(in crate::orm_tools) authorization_code: String,
    pub(in crate::orm_tools) policy_version: Option<String>,
    pub(in crate::orm_tools) authorization_state_digest: Option<String>,
    pub(in crate::orm_tools) application_audit_ref: Option<String>,
    pub(in crate::orm_tools) failure_code: Option<crate::AiApplicationToolFailureCode>,
}

pub(in crate::orm_tools) struct ApprovedExecutionOutcome {
    pub(in crate::orm_tools) model_output: serde_json::Value,
    pub(in crate::orm_tools) classification: DataClassification,
    pub(in crate::orm_tools) source_trust: AiSourceTrust,
    pub(in crate::orm_tools) failure_code: Option<crate::AiApplicationToolFailureCode>,
    pub(in crate::orm_tools) policy_version: Option<String>,
    pub(in crate::orm_tools) authorization_digest: Option<String>,
    pub(in crate::orm_tools) audit_ref: Option<String>,
}

pub(in crate::orm_tools) struct BrokerToolOutcome {
    pub(in crate::orm_tools) execution: ToolExecutionOutcome,
    pub(in crate::orm_tools) disclosure_fingerprint: String,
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
pub(in crate::orm_tools) enum UnapprovedToolMode {
    ReadOnly,
    AutomaticMutation,
}
