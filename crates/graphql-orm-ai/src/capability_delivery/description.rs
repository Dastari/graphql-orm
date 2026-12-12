//! Bounded planning contract of one loaded capability.

use std::collections::BTreeSet;

use serde_json::json;

use super::constants::AI_CAPABILITY_BROKER_VERSION;
use super::description_examples::{inline_id_read_summary, ungrouped_count_example};
use super::loaded_binding::AiLoadedCapabilityBinding;
use super::response_bounds::DESCRIPTION_SIGNATURES_BYTES_EXCEEDED;
use crate::{
    AiApprovalRule, AiCapabilityIndexEntry, AiCapabilityKind, AiError, AiSharedTypePlanSchema,
    AiToolCatalog, AiToolId,
};

/// Bounded authority-neutral planning contract for one loaded capability.
///
/// Holding a description proves that the exact current capability was loaded
/// under the current principal and current host policy at describe time. It is
/// not execution authority: [`AiCapabilityDiscoveryBroker::authorize_execution`](super::AiCapabilityDiscoveryBroker::authorize_execution)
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
                DESCRIPTION_SIGNATURES_BYTES_EXCEEDED.to_owned(),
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
                DESCRIPTION_SIGNATURES_BYTES_EXCEEDED.to_owned(),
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

    /// Renders the normal describe metadata for the simple first-page
    /// operations only.
    pub(super) fn for_inline_id_reads(
        mut self,
        catalog: &AiToolCatalog,
        maximum_bytes: u32,
    ) -> Option<Self> {
        let metadata = self.contract["operations"].as_array_mut()?;
        let mut list = Vec::new();
        let mut keyset = Vec::new();
        for (operation, metadata) in self.operations.into_iter().zip(std::mem::take(metadata)) {
            let shape = metadata["shape"].as_str()?;
            if !matches!(shape, "list" | "keyset_list") {
                continue;
            }
            let capability = catalog
                .exact_query_capability(
                    operation.capability_id(),
                    operation.capability_fingerprint(),
                )
                .ok()?;
            if shape == "list" {
                list.push((operation, metadata, capability));
            } else if capability.supports_continuation() {
                // An authorization scan shares the shape but has no
                // compiler-owned continuation contract.
                keyset.push((operation, metadata, capability));
            }
        }
        self.operations = Vec::new();
        let mut summaries = Vec::new();
        for roots in [list, keyset] {
            let Ok([(operation, operation_metadata, capability)]) = <[_; 1]>::try_from(roots)
            else {
                continue;
            };
            let Some(summary) = inline_id_read_summary(capability) else {
                continue;
            };
            self.operations.push(operation);
            metadata.push(operation_metadata);
            summaries.push(summary);
        }
        if summaries.is_empty() {
            return None;
        }
        let description = self
            .with_operation_signatures(summaries, maximum_bytes)
            .ok()?;
        (description.contract["signaturesAvailable"] != false).then_some(description)
    }

    /// Adds a compiler-checked example to ordinary describe for the single
    /// admitted generated aggregate, when it fits both metadata budgets.
    ///
    /// The caller must apply normal tool-result egress checks. The example
    /// grants no authority and execute must reauthorize its loaded operation.
    /// Returns whether it added the example.
    #[doc(hidden)]
    pub fn add_ungrouped_count_example(
        &mut self,
        catalog: &AiToolCatalog,
        maximum_describe_bytes: u32,
        maximum_model_output_bytes: usize,
    ) -> bool {
        let Some(metadata) = self.contract["operations"].as_array() else {
            return false;
        };
        let mut aggregates = metadata
            .iter()
            .enumerate()
            .filter(|(_, summary)| summary["shape"] == "aggregate");
        let Some((position, summary)) = aggregates.next() else {
            return false;
        };
        if aggregates.next().is_some()
            || !summary["signature"].is_string()
            || summary.get("ungroupedCount").is_some()
        {
            return false;
        }
        let Some(example) = self
            .operations
            .get(position)
            .filter(|operation| summary["operation"] == operation.operation_name())
            .and_then(|operation| ungrouped_count_example(operation, catalog))
        else {
            return false;
        };

        self.contract["operations"][position]["ungroupedCount"] = example;
        let maximum_bytes = (maximum_describe_bytes as usize).min(maximum_model_output_bytes);
        if serde_json::to_vec(&self.contract).is_ok_and(|encoded| encoded.len() <= maximum_bytes) {
            return true;
        }
        // Preserve the ordinary signatures and type pages on a budget miss.
        self.contract["operations"][position]
            .as_object_mut()
            .expect("the aggregate summary was just enriched")
            .remove("ungroupedCount");
        false
    }

    /// Consumes the description and returns the one bounded model result.
    pub fn into_model_result(self) -> serde_json::Value {
        self.contract
    }
}

/// Model-facing effect of executing one described generated mutation:
/// `automatic`, or `approval_required` when nothing runs until a person
/// approves the exact request. A generated subscription's effect is `wait`:
/// execute parks the run until one bounded outcome. Reads carry no effect.
fn capability_effect(entry: &AiCapabilityIndexEntry) -> Option<&'static str> {
    match (entry.kind, entry.approval) {
        (AiCapabilityKind::GeneratedMutation, AiApprovalRule::None) => Some("automatic"),
        (AiCapabilityKind::GeneratedMutation, _) => Some("approval_required"),
        (AiCapabilityKind::GeneratedSubscription, _) => Some("wait"),
        _ => None,
    }
}

/// Model-facing usage note of every broker version 3 description.
const DESCRIBE_USAGE: &str = "Each operation has a typed signature. Expand a named type from inputTypes, select or select.<path> with graphql_capabilities_describe_type (loadedReference, operation, type). Execute with loadedReference, operation, arguments as dotted leaf paths (for example where.status.eq) and selections as dotted scalar paths. For an ungrouped COUNT on an aggregate operation, omit the grouping argument and use no selections. An operation marked continuation returns a continuation handle while more rows exist; execute again with loadedReference, operation and continuation only to read the next page.";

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
    let mut contract = json!({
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
        "usage": DESCRIBE_USAGE,
        "operations": operations,
    });
    if let (Some(effect), Some(object)) = (capability_effect(entry), contract.as_object_mut()) {
        object.insert("effect".to_owned(), json!(effect));
    }
    contract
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
