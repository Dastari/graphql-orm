//! Broker describe, describe-type, and execute result contracts and model-facing builders.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::{AiCapabilityIndexEntry, AiCapabilityKind, AiError, AiSharedTypePlanSchema, AiToolId};

#[cfg(doc)]
use super::AiCapabilityDiscoveryBroker;
use super::arguments::AI_CAPABILITY_TYPE_UNKNOWN;
use super::binding::AiLoadedCapabilityBinding;
use super::limits::AI_CAPABILITY_BROKER_VERSION;

/// Bounded authority-neutral planning contract for one loaded capability.
///
/// Holding a description proves that the exact current capability was loaded
/// under the current principal and current host policy at describe time. It is
/// not execution authority: [`AiCapabilityDiscoveryBroker::authorize_execution`]
/// runs again immediately before any resolver is reached.
#[derive(Clone, Debug)]
pub struct AiCapabilityDescription {
    pub(super) loaded_reference: String,
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
    pub(super) operations: Vec<AiCapabilityDescribedOperation>,
    pub(super) contract: serde_json::Value,
}

impl AiCapabilityDescription {
    /// Opaque non-authoritative reference the model presents to execute.
    pub fn loaded_reference(&self) -> &str {
        &self.loaded_reference
    }

    /// Stable capability identifier that was loaded.
    pub const fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Capability family that was loaded.
    pub const fn capability_kind(&self) -> AiCapabilityKind {
        self.capability_kind
    }

    /// Exact loaded capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Bounded model-visible planning contract.
    pub const fn contract(&self) -> &serde_json::Value {
        &self.contract
    }

    /// Operations of the description, in the order of the contract's
    /// `operations` list: every admitted operation of an entity capability,
    /// or the capability's own single operation.
    pub fn operations(&self) -> &[AiCapabilityDescribedOperation] {
        &self.operations
    }

    /// Attaches one signature summary to each operation, in
    /// [`Self::operations`] order, typically
    /// [`crate::AiCapabilitySignature::summary`].
    ///
    /// The members of each summary are merged into that operation of the
    /// contract. When the contract would exceed `maximum_bytes`, any
    /// `planSchema` member is dropped first; if it still does not fit, every
    /// signature is dropped and `signaturesAvailable` is `false`. Nothing is
    /// truncated.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the number of summaries
    /// differs from the number of operations, a summary is not an object, or
    /// even the contract without signatures exceeds `maximum_bytes`.
    pub fn with_operation_signatures(
        mut self,
        summaries: Vec<serde_json::Value>,
        maximum_bytes: u32,
    ) -> Result<Self, AiError> {
        let invalid =
            || AiError::InvalidConfiguration("capability planning contract is invalid".to_owned());
        if summaries.len() != self.operations.len() {
            return Err(invalid());
        }
        let base = self.contract.clone();
        let fits = |contract: &serde_json::Value| {
            serde_json::to_vec(contract)
                .is_ok_and(|encoded| encoded.len() <= maximum_bytes as usize)
        };
        let merge = |contract: &mut serde_json::Value, keep_plan_schema: bool| {
            let operations = contract
                .get_mut("operations")
                .and_then(serde_json::Value::as_array_mut)
                .ok_or_else(invalid)?;
            if operations.len() != summaries.len() {
                return Err(invalid());
            }
            for (operation, summary) in operations.iter_mut().zip(&summaries) {
                let (Some(target), Some(source)) = (operation.as_object_mut(), summary.as_object())
                else {
                    return Err(invalid());
                };
                for (key, value) in source {
                    if key == "planSchema" && !keep_plan_schema {
                        continue;
                    }
                    if key != "operation" {
                        target.insert(key.clone(), value.clone());
                    }
                }
            }
            Ok(())
        };
        for keep_plan_schema in [true, false] {
            let mut contract = base.clone();
            merge(&mut contract, keep_plan_schema)?;
            if fits(&contract) {
                self.contract = contract;
                return Ok(self);
            }
        }
        let mut contract = base;
        if let Some(object) = contract.as_object_mut() {
            object.insert("signaturesAvailable".to_owned(), json!(false));
        }
        if !fits(&contract) {
            return Err(AiError::InvalidConfiguration(
                "capability planning contract exceeds its deployment bound".to_owned(),
            ));
        }
        self.contract = contract;
        Ok(self)
    }

    /// Attaches the exact compact plan schema of the loaded capability.
    ///
    /// The schema is the same closed provider-facing plan contract eager
    /// delivery would have sent, now delivered once for one capability instead
    /// of for the whole catalogue. An oversized schema is omitted rather than
    /// truncated, and the contract records that fact.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the contract can no
    /// longer be canonically serialized.
    pub fn with_plan_schema(
        mut self,
        plan_schema: serde_json::Value,
        maximum_bytes: u32,
    ) -> Result<Self, AiError> {
        {
            let Some(contract) = self.contract.as_object_mut() else {
                return Err(AiError::InvalidConfiguration(
                    "capability planning contract is invalid".to_owned(),
                ));
            };
            contract.insert("planSchema".to_owned(), plan_schema);
            contract.insert("planSchemaAvailable".to_owned(), json!(true));
        }
        let fits = serde_json::to_vec(&self.contract)
            .map(|encoded| encoded.len() <= maximum_bytes as usize)
            .unwrap_or(false);
        if fits {
            return Ok(self);
        }
        let contract = self
            .contract
            .as_object_mut()
            .expect("the planning contract was proven to be an object");
        contract.remove("planSchema");
        contract.insert("planSchemaAvailable".to_owned(), json!(false));
        if serde_json::to_vec(&self.contract)
            .map_or(true, |encoded| encoded.len() > maximum_bytes as usize)
        {
            return Err(AiError::InvalidConfiguration(
                "capability planning contract exceeds its deployment bound".to_owned(),
            ));
        }
        Ok(self)
    }

    /// Attaches the plan schema of the loaded capability with each repeated
    /// input type defined once under `planSchema.types`.
    ///
    /// The contract is the one [`Self::with_plan_schema`] would attach, in
    /// fewer bytes: a `{"$ref": "#/types/<Name>"}` stands for the named
    /// definition, and the execute arguments are unchanged. The same size
    /// bound and omission rule apply.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when the contract can no
    /// longer be canonically serialized.
    pub fn with_shared_type_plan_schema(
        mut self,
        plan_schema: &AiSharedTypePlanSchema,
        maximum_bytes: u32,
    ) -> Result<Self, AiError> {
        if !plan_schema.types().is_empty()
            && let Some(contract) = self.contract.as_object_mut()
        {
            contract.insert(
                "planSchemaTypeReferences".to_owned(),
                json!(
                    "A {\"$ref\": \"#/types/<Name>\"} in planSchema stands for planSchema.types.<Name>."
                ),
            );
        }
        self.with_plan_schema(plan_schema.to_model_schema(), maximum_bytes)
    }

    /// Consumes the description and returns the one bounded model result.
    pub fn into_model_result(self) -> serde_json::Value {
        self.contract
    }
}

/// Authorized broker execution of one exact previously loaded capability.
///
/// Construction proves that the loaded binding is unexpired, still bound to
/// this run/attempt/lease/provider session, still matches the current index,
/// and still passes current host policy. Ordinary resolver authorization is
/// still applied by [`crate::AiRuntime::execute_query_capability`].
#[derive(Clone, Debug)]
pub struct AiCapabilityExecution {
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
    pub(super) audit_reference: String,
    pub(super) plan: serde_json::Value,
}

impl AiCapabilityExecution {
    /// Exact capability to execute.
    pub const fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Capability family to execute: a generated query, or a reviewed static
    /// tool the run admitted to the broker.
    pub const fn capability_kind(&self) -> AiCapabilityKind {
        self.capability_kind
    }

    /// Exact capability fingerprint proven at load and re-proven at execution.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Opaque non-authoritative audit reference of the loaded binding.
    pub fn audit_reference(&self) -> &str {
        &self.audit_reference
    }

    /// Closed compact plan handed to the authoritative capability compiler.
    ///
    /// For a reviewed static tool this is the tool's argument object, which
    /// the registered argument schema validates before the resolver runs.
    pub const fn plan(&self) -> &serde_json::Value {
        &self.plan
    }

    /// Consumes the execution and returns the closed compact plan, or the
    /// argument object of a reviewed static tool.
    pub fn into_plan(self) -> serde_json::Value {
        self.plan
    }
}

pub(super) fn candidate_value(candidate: &crate::AiCapabilitySearchCandidate) -> serde_json::Value {
    let mut value = json!({
        "capabilityId": candidate.id.as_str(),
        "kind": candidate.kind,
        "name": candidate.name,
        "description": candidate.description,
        "namespace": candidate.namespace,
        "entity": candidate.entity_name,
        "operation": candidate.operation_name,
        "shape": candidate.operation_shape,
        "candidateFingerprint": candidate.entry_fingerprint,
    });
    if !candidate.operations.is_empty()
        && let Some(object) = value.as_object_mut()
    {
        object.remove("operation");
        object.insert(
            "operations".to_owned(),
            candidate
                .operations
                .iter()
                .map(|operation| {
                    json!({"operation": operation.operation_name, "shape": operation.operation_shape})
                })
                .collect(),
        );
    }
    value
}

/// Model-facing usage note of every broker version 2 description.
const DESCRIBE_USAGE: &str = "Each operation has a typed signature. Expand a named type from inputTypes, select or select.<path> with graphql_capabilities_describe_type (loadedReference, operation, type). Execute with loadedReference, operation, arguments as dotted leaf paths (for example where.status.eq) and selections as dotted scalar paths.";

pub(super) fn planning_contract(
    entry: &AiCapabilityIndexEntry,
    loaded: &AiLoadedCapabilityBinding,
    loaded_reference: &str,
    expires_in_seconds: i64,
) -> serde_json::Value {
    // Entity-level shapes and bounds count only the roots this principal
    // may use, never a denied one.
    let admitted = loaded
        .operations
        .iter()
        .map(|operation| operation.capability_id.clone())
        .collect::<BTreeSet<_>>();
    let operations = if entry.kind == AiCapabilityKind::GeneratedEntity {
        loaded
            .operations
            .iter()
            .filter_map(|operation| {
                let member = entry
                    .operations
                    .iter()
                    .find(|member| member.capability_id == operation.capability_id)?;
                Some(json!({
                    "operation": member.operation_name,
                    "shape": member.operation_shape,
                    "description": member.description,
                    "resultRecordCost": member.result_record_cost,
                }))
            })
            .collect::<Vec<_>>()
    } else {
        vec![json!({
            "operation": entry.operation_name,
            "shape": entry.operation_shape,
            "description": entry.description,
            "resultRecordCost": entry.result_record_cost,
        })]
    };
    json!({
        "version": AI_CAPABILITY_BROKER_VERSION,
        "loadedReference": loaded_reference,
        "expiresInSeconds": expires_in_seconds,
        "capabilityId": entry.id.as_str(),
        "kind": entry.kind,
        "name": entry.name,
        "description": entry.description,
        "namespace": entry.namespace,
        "entity": entry.entity_name,
        "resultClassification": entry.result_classification,
        "resultDescription": entry.admitted_result_description(&admitted),
        "resultRecordCost": entry.admitted_result_record_cost(&admitted),
        "risk": entry.risk,
        "approval": entry.approval,
        "aggregates": entry.aggregate_features,
        "candidateFingerprint": entry.fingerprint,
        "usage": DESCRIBE_USAGE,
        "operations": operations,
    })
}

/// One operation of a described capability: the exact root whose signature
/// the host attaches to the description.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AiCapabilityDescribedOperation {
    pub(super) operation_name: String,
    pub(super) capability_id: AiToolId,
    pub(super) capability_kind: AiCapabilityKind,
    pub(super) capability_fingerprint: String,
}

impl AiCapabilityDescribedOperation {
    /// Public operation name the model passes as `operation`.
    pub fn operation_name(&self) -> &str {
        &self.operation_name
    }

    /// Exact root capability of this operation.
    pub const fn capability_id(&self) -> &AiToolId {
        &self.capability_id
    }

    /// Family of the root: a generated query, or a brokered static tool.
    pub const fn capability_kind(&self) -> AiCapabilityKind {
        self.capability_kind
    }

    /// Exact root capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }
}

/// Authorized `describe_type` request: one named type of one loaded
/// operation's signature.
///
/// Construction proves the loaded reference belongs to this run and the
/// capability and operation still pass current fingerprint and host-policy
/// checks. The host renders the page from the registered capability with
/// [`crate::AiCapabilitySignature::describe_type`].
#[derive(Clone, Debug)]
pub struct AiCapabilityTypeRequest {
    pub(super) operation: AiCapabilityDescribedOperation,
    pub(super) type_name: String,
    pub(super) offset: u32,
    pub(super) limit: u16,
    /// Index descriptions of the capability's top-level scalar fields and
    /// relationships, added to the root selection page.
    pub(super) field_descriptions: BTreeMap<String, String>,
}

impl AiCapabilityTypeRequest {
    /// Exact root operation the type belongs to.
    pub const fn operation(&self) -> &AiCapabilityDescribedOperation {
        &self.operation
    }

    /// Requested type name.
    pub fn type_name(&self) -> &str {
        &self.type_name
    }

    /// First field or value of the requested page.
    pub const fn offset(&self) -> u32 {
        self.offset
    }

    /// Maximum fields or values in the requested page.
    pub const fn limit(&self) -> u16 {
        self.limit
    }

    /// Renders the page from the operation's signature.
    ///
    /// The root selection page also carries each top-level field's
    /// model-safe index description.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] carrying
    /// [`AI_CAPABILITY_TYPE_UNKNOWN`] when the signature defines no such type.
    pub fn render(
        &self,
        signature: &crate::AiCapabilitySignature,
    ) -> Result<serde_json::Value, AiError> {
        let mut page = signature
            .describe_type(&self.type_name, self.offset, self.limit)
            .ok_or_else(|| AiError::InvalidInput(AI_CAPABILITY_TYPE_UNKNOWN.to_owned()))?;
        if self.type_name == crate::AI_CAPABILITY_SELECTION_TYPE
            && let Some(fields) = page
                .get_mut("fields")
                .and_then(serde_json::Value::as_array_mut)
        {
            for field in fields {
                let description = field
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|name| self.field_descriptions.get(name))
                    .filter(|description| !description.is_empty())
                    .cloned();
                if let (Some(object), Some(description)) = (field.as_object_mut(), description) {
                    object.insert("description".to_owned(), json!(description));
                }
            }
        }
        if let Some(object) = page.as_object_mut() {
            object.insert("operation".to_owned(), json!(self.operation.operation_name));
        }
        Ok(page)
    }
}
