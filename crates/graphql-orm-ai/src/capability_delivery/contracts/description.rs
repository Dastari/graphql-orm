//! Bounded planning contract description for one loaded capability.

use serde_json::json;

use crate::{AiCapabilityKind, AiError, AiSharedTypePlanSchema, AiToolId};

#[cfg(doc)]
use super::super::AiCapabilityDiscoveryBroker;
use super::type_request::AiCapabilityDescribedOperation;

/// Bounded authority-neutral planning contract for one loaded capability.
///
/// Holding a description proves that the exact current capability was loaded
/// under the current principal and current host policy at describe time. It is
/// not execution authority: [`AiCapabilityDiscoveryBroker::authorize_execution`]
/// runs again immediately before any resolver is reached.
#[derive(Clone, Debug)]
pub struct AiCapabilityDescription {
    pub(in crate::capability_delivery) loaded_reference: String,
    pub(in crate::capability_delivery) capability_id: AiToolId,
    pub(in crate::capability_delivery) capability_kind: AiCapabilityKind,
    pub(in crate::capability_delivery) capability_fingerprint: String,
    pub(in crate::capability_delivery) operations: Vec<AiCapabilityDescribedOperation>,
    pub(in crate::capability_delivery) contract: serde_json::Value,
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
