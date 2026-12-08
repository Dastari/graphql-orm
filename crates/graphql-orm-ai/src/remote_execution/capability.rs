use serde::{Deserialize, Serialize};

use crate::sha256::valid_sha256;
use crate::{
    AiRegisteredToolExecutionBinding, AiRegisteredToolExecutionKind, AiToolId, AiToolOperationKind,
    GraphqlExecutionTarget, GraphqlExecutionTargetId, GraphqlGeneratedOperationKind,
    ToolExecutionError, ToolGraphqlRequest,
};

use super::policy::AiRemoteGraphqlOperationPolicy;
use super::validation::request_matches_operation;

/// Closed origin of an exact remote GraphQL capability binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiRemoteGraphqlCapabilityKind {
    /// Exact static descriptor admitted through current host tool policy.
    StaticOperation,
    /// Exact generated query admitted through active target policy.
    GeneratedQuery,
    /// Exact generated mutation admitted through current mutation policy.
    GeneratedMutation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum AiRemoteGraphqlCapabilityBindingInner {
    StaticOperation {
        operation_kind: AiToolOperationKind,
        tool_id: AiToolId,
        tool_fingerprint: String,
    },
    GeneratedQuery {
        operation_kind: GraphqlGeneratedOperationKind,
        capability_id: AiToolId,
        capability_fingerprint: String,
        compiled_tool_fingerprint: String,
        target_id: GraphqlExecutionTargetId,
        finished_schema_fingerprint: String,
        semantic_fingerprint_algorithm: String,
        semantic_catalog_fingerprint: String,
        semantic_operation_fingerprint: String,
        root_field: String,
    },
    GeneratedMutation {
        operation_kind: GraphqlGeneratedOperationKind,
        capability_id: AiToolId,
        capability_fingerprint: String,
        compiled_tool_fingerprint: String,
        target_id: GraphqlExecutionTargetId,
        finished_schema_fingerprint: String,
        semantic_fingerprint_algorithm: String,
        semantic_catalog_fingerprint: String,
        semantic_operation_fingerprint: String,
        root_field: String,
    },
}

/// Immutable crate-authored identity of the registered capability used for
/// one remote GraphQL invocation.
///
/// The remote adapter constructs this value only from the exact descriptor or
/// generated operation binding already admitted by the authenticated runtime. It
/// is descriptive delegation evidence, not user authority, target policy, or
/// resolver authorization. Its private representation intentionally exposes
/// read-only accessors but no host constructor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AiRemoteGraphqlCapabilityBinding(AiRemoteGraphqlCapabilityBindingInner);

impl AiRemoteGraphqlCapabilityBinding {
    /// Returns the static or generated capability origin.
    pub const fn kind(&self) -> AiRemoteGraphqlCapabilityKind {
        match self.0 {
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { .. } => {
                AiRemoteGraphqlCapabilityKind::StaticOperation
            }
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery { .. } => {
                AiRemoteGraphqlCapabilityKind::GeneratedQuery
            }
            AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation { .. } => {
                AiRemoteGraphqlCapabilityKind::GeneratedMutation
            }
        }
    }

    /// Returns the exact static tool ID or generated capability ID.
    pub const fn capability_id(&self) -> &AiToolId {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { tool_id, .. } => tool_id,
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery { capability_id, .. }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation { capability_id, .. } => {
                capability_id
            }
        }
    }

    /// Returns the registered static descriptor fingerprint or generated
    /// provider capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation {
                tool_fingerprint, ..
            } => tool_fingerprint,
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery {
                capability_fingerprint,
                ..
            }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation {
                capability_fingerprint,
                ..
            } => capability_fingerprint,
        }
    }

    /// Returns the exact compiled descriptor fingerprint. For static tools it
    /// is identical to [`Self::capability_fingerprint`].
    pub fn compiled_tool_fingerprint(&self) -> &str {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation {
                tool_fingerprint, ..
            } => tool_fingerprint,
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery {
                compiled_tool_fingerprint,
                ..
            }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation {
                compiled_tool_fingerprint,
                ..
            } => compiled_tool_fingerprint,
        }
    }

    /// Returns the exact operation kind.
    pub const fn operation_kind(&self) -> AiToolOperationKind {
        match self.0 {
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { operation_kind, .. } => {
                operation_kind
            }
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery { operation_kind, .. }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation { operation_kind, .. } => {
                match operation_kind {
                    GraphqlGeneratedOperationKind::Query => AiToolOperationKind::Query,
                    GraphqlGeneratedOperationKind::Mutation => AiToolOperationKind::Mutation,
                    GraphqlGeneratedOperationKind::Subscription => {
                        AiToolOperationKind::Subscription
                    }
                    _ => AiToolOperationKind::Internal,
                }
            }
        }
    }

    /// Returns the generated operation's logical target, or `None` for a static
    /// descriptor.
    pub const fn generated_target_id(&self) -> Option<&GraphqlExecutionTargetId> {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery { target_id, .. }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation { target_id, .. } => {
                Some(target_id)
            }
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { .. } => None,
        }
    }

    /// Returns the generated operation's active finished-schema fingerprint.
    pub fn generated_finished_schema_fingerprint(&self) -> Option<&str> {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery {
                finished_schema_fingerprint,
                ..
            }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation {
                finished_schema_fingerprint,
                ..
            } => Some(finished_schema_fingerprint),
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { .. } => None,
        }
    }

    /// Returns the generated operation's semantic fingerprint algorithm.
    pub fn generated_semantic_fingerprint_algorithm(&self) -> Option<&str> {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery {
                semantic_fingerprint_algorithm,
                ..
            }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation {
                semantic_fingerprint_algorithm,
                ..
            } => Some(semantic_fingerprint_algorithm),
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { .. } => None,
        }
    }

    /// Returns the generated operation's exact semantic-catalogue fingerprint.
    pub fn generated_semantic_catalog_fingerprint(&self) -> Option<&str> {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery {
                semantic_catalog_fingerprint,
                ..
            }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation {
                semantic_catalog_fingerprint,
                ..
            } => Some(semantic_catalog_fingerprint),
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { .. } => None,
        }
    }

    /// Returns the generated operation's exact semantic-operation fingerprint.
    pub fn generated_semantic_operation_fingerprint(&self) -> Option<&str> {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery {
                semantic_operation_fingerprint,
                ..
            }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation {
                semantic_operation_fingerprint,
                ..
            } => Some(semantic_operation_fingerprint),
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { .. } => None,
        }
    }

    /// Returns the generated operation's exact public root field.
    pub fn generated_root_field(&self) -> Option<&str> {
        match &self.0 {
            AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery { root_field, .. }
            | AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation { root_field, .. } => {
                Some(root_field)
            }
            AiRemoteGraphqlCapabilityBindingInner::StaticOperation { .. } => None,
        }
    }

    pub(super) fn from_registered(
        registered: &AiRegisteredToolExecutionBinding,
        target: &GraphqlExecutionTarget,
        request: &ToolGraphqlRequest,
        policy: AiRemoteGraphqlOperationPolicy,
    ) -> Result<Self, ToolExecutionError> {
        if !valid_sha256(registered.tool_fingerprint())
            || !registered.matches_request(request)
            || !policy.permits(registered.operation_kind())
            || request.contract.target_id != target.id
            || request.contract.schema_fingerprint != target.schema_fingerprint
            || !request_matches_operation(request, registered.operation_kind())
        {
            return Err(ToolExecutionError::StaleContract);
        }
        match registered.kind() {
            AiRegisteredToolExecutionKind::StaticOperation => {
                if registered.generated_capability_fingerprint().is_some() {
                    return Err(ToolExecutionError::StaleContract);
                }
                Ok(Self(
                    AiRemoteGraphqlCapabilityBindingInner::StaticOperation {
                        operation_kind: registered.operation_kind(),
                        tool_id: registered.tool_id().clone(),
                        tool_fingerprint: registered.tool_fingerprint().to_owned(),
                    },
                ))
            }
            AiRegisteredToolExecutionKind::GeneratedQuery
            | AiRegisteredToolExecutionKind::GeneratedMutation => {
                let mutation =
                    registered.kind() == AiRegisteredToolExecutionKind::GeneratedMutation;
                let operation_kind = if mutation {
                    GraphqlGeneratedOperationKind::Mutation
                } else {
                    GraphqlGeneratedOperationKind::Query
                };
                let capability_fingerprint = registered
                    .generated_capability_fingerprint()
                    .filter(|value| valid_sha256(value))
                    .ok_or(ToolExecutionError::StaleContract)?;
                let semantic = request
                    .contract
                    .semantic_operation()
                    .ok_or(ToolExecutionError::StaleContract)?;
                if registered.operation_kind()
                    != if mutation {
                        AiToolOperationKind::Mutation
                    } else {
                        AiToolOperationKind::Query
                    }
                    || semantic.kind() != operation_kind
                    || request.contract.target_id != target.id
                    || request.contract.schema_fingerprint != target.schema_fingerprint
                {
                    return Err(ToolExecutionError::StaleContract);
                }
                Ok(Self(if mutation {
                    AiRemoteGraphqlCapabilityBindingInner::GeneratedMutation {
                        operation_kind,
                        capability_id: registered.tool_id().clone(),
                        capability_fingerprint: capability_fingerprint.to_owned(),
                        compiled_tool_fingerprint: registered.tool_fingerprint().to_owned(),
                        target_id: target.id.clone(),
                        finished_schema_fingerprint: target.schema_fingerprint.clone(),
                        semantic_fingerprint_algorithm: semantic.fingerprint_algorithm().to_owned(),
                        semantic_catalog_fingerprint: semantic.catalog_fingerprint().to_owned(),
                        semantic_operation_fingerprint: semantic.operation_fingerprint().to_owned(),
                        root_field: semantic.field_name().to_owned(),
                    }
                } else {
                    AiRemoteGraphqlCapabilityBindingInner::GeneratedQuery {
                        operation_kind,
                        capability_id: registered.tool_id().clone(),
                        capability_fingerprint: capability_fingerprint.to_owned(),
                        compiled_tool_fingerprint: registered.tool_fingerprint().to_owned(),
                        target_id: target.id.clone(),
                        finished_schema_fingerprint: target.schema_fingerprint.clone(),
                        semantic_fingerprint_algorithm: semantic.fingerprint_algorithm().to_owned(),
                        semantic_catalog_fingerprint: semantic.catalog_fingerprint().to_owned(),
                        semantic_operation_fingerprint: semantic.operation_fingerprint().to_owned(),
                        root_field: semantic.field_name().to_owned(),
                    }
                }))
            }
        }
    }
}
