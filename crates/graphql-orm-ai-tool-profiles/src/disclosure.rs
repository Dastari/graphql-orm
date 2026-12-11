//! Static, server-owned disclosure schemas for model-visible tool results.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{AiError, DataClassification};

const MAXIMUM_DISCLOSURE_SCHEMA_DEPTH: usize = 64;
const MAXIMUM_IDENTITY_FIELDS: usize = 8;
const MAXIMUM_IDENTITY_VALUE_BYTES: usize = 1_024;

/// Exact ordered identities required from a bounded result list.
///
/// This reusable validator binds server-selected result labels (for example,
/// aggregate field/operator pairs) to the protected disclosure schema. It is
/// not model-authored and never grants access to an otherwise hidden field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiDisclosureListIdentity {
    /// Object fields forming one identity tuple, in exact order.
    pub fields: Box<[String]>,
    /// Exact ordered tuples required from the result list.
    pub expected: Box<[Box<[serde_json::Value]>]>,
}

impl AiDisclosureListIdentity {
    /// Builds an exact ordered identity contract.
    ///
    /// Validation occurs when the enclosing [`AiDisclosureSchema`] is built.
    pub fn exact(
        fields: impl IntoIterator<Item = String>,
        expected: impl IntoIterator<Item = Vec<serde_json::Value>>,
    ) -> Self {
        Self {
            fields: fields.into_iter().collect::<Vec<_>>().into_boxed_slice(),
            expected: expected
                .into_iter()
                .map(Vec::into_boxed_slice)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        }
    }

    fn validate(&self, maximum_items: u32) -> Result<(), AiError> {
        let unique_fields = self
            .fields
            .iter()
            .collect::<std::collections::BTreeSet<_>>();
        if self.fields.is_empty()
            || self.fields.len() > MAXIMUM_IDENTITY_FIELDS
            || unique_fields.len() != self.fields.len()
            || self.fields.iter().any(|field| !valid_identity_field(field))
            || self.expected.len() > maximum_items as usize
            || self.expected.iter().any(|identity| {
                identity.len() != self.fields.len()
                    || identity.iter().any(|value| match value {
                        serde_json::Value::Null
                        | serde_json::Value::Bool(_)
                        | serde_json::Value::Number(_) => false,
                        serde_json::Value::String(value) => {
                            value.is_empty()
                                || value.len() > MAXIMUM_IDENTITY_VALUE_BYTES
                                || value.chars().any(char::is_control)
                        }
                        serde_json::Value::Array(_) | serde_json::Value::Object(_) => true,
                    })
            })
        {
            return Err(AiError::InvalidConfiguration(
                "disclosure list identity is invalid".to_owned(),
            ));
        }
        Ok(())
    }
}

fn valid_identity_field(value: &str) -> bool {
    let mut bytes = value.bytes();
    !value.starts_with("__")
        && matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

/// Whether a selected result node may ever leave the application boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiDisclosureDisposition {
    /// The node may be disclosed subject to its classification and egress policy.
    Exportable,
    /// The node is structurally forbidden from model/provider disclosure.
    NeverExport,
}

/// Static disclosure policy shared by a result node and its descendants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiDisclosureRule {
    /// Minimum confidentiality classification assigned by server-owned metadata.
    pub classification: DataClassification,
    /// Structural export eligibility.
    pub disposition: AiDisclosureDisposition,
}

impl AiDisclosureRule {
    /// Creates an exportable rule with the supplied minimum classification.
    pub const fn exportable(classification: DataClassification) -> Self {
        Self {
            classification,
            disposition: AiDisclosureDisposition::Exportable,
        }
    }

    /// Creates a node that must never be included in model-facing output.
    pub const fn never_export(classification: DataClassification) -> Self {
        Self {
            classification,
            disposition: AiDisclosureDisposition::NeverExport,
        }
    }
}

/// Exact recursive shape of a server-owned result projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum AiDisclosureShape {
    /// A JSON string, number, boolean, or null value.
    Scalar {
        /// Static rule for this value.
        rule: AiDisclosureRule,
    },
    /// An object with a closed set of allowed fields.
    Object {
        /// Static rule for the object container.
        rule: AiDisclosureRule,
        /// Server-owned field shapes. Unknown result fields are rejected.
        fields: BTreeMap<String, AiDisclosureShape>,
    },
    /// A bounded list whose items all use one static shape.
    List {
        /// Static rule for the list container.
        rule: AiDisclosureRule,
        /// Maximum number of model-visible list entries.
        maximum_items: u32,
        /// Optional exact ordered identity contract for object entries.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<AiDisclosureListIdentity>,
        /// Static item shape.
        item: Box<AiDisclosureShape>,
    },
}

impl AiDisclosureShape {
    /// Creates a scalar shape.
    pub const fn scalar(rule: AiDisclosureRule) -> Self {
        Self::Scalar { rule }
    }

    /// Creates a closed object shape.
    pub fn object(
        rule: AiDisclosureRule,
        fields: impl IntoIterator<Item = (String, AiDisclosureShape)>,
    ) -> Self {
        Self::Object {
            rule,
            fields: fields.into_iter().collect(),
        }
    }

    /// Creates a bounded list shape.
    pub fn list(rule: AiDisclosureRule, maximum_items: u32, item: AiDisclosureShape) -> Self {
        Self::List {
            rule,
            maximum_items,
            identity: None,
            item: Box::new(item),
        }
    }

    /// Creates a bounded list with an exact ordered item-identity contract.
    pub fn list_with_identity(
        rule: AiDisclosureRule,
        maximum_items: u32,
        item: AiDisclosureShape,
        identity: AiDisclosureListIdentity,
    ) -> Self {
        Self::List {
            rule,
            maximum_items,
            identity: Some(identity),
            item: Box::new(item),
        }
    }

    fn validate(&self, depth: usize) -> Result<(), AiError> {
        if depth > MAXIMUM_DISCLOSURE_SCHEMA_DEPTH {
            return Err(AiError::InvalidConfiguration(
                "disclosure schema exceeds maximum nesting depth".to_owned(),
            ));
        }
        match self {
            Self::Scalar { .. } => Ok(()),
            Self::Object { fields, .. } => {
                if fields
                    .keys()
                    .any(|field| field.is_empty() || field.starts_with("__"))
                {
                    return Err(AiError::InvalidConfiguration(
                        "disclosure schema contains an invalid field".to_owned(),
                    ));
                }
                for shape in fields.values() {
                    shape.validate(depth + 1)?;
                }
                Ok(())
            }
            Self::List {
                maximum_items,
                identity,
                item,
                ..
            } => {
                if *maximum_items == 0 {
                    return Err(AiError::InvalidConfiguration(
                        "disclosure list limit must be positive".to_owned(),
                    ));
                }
                if let Some(identity) = identity {
                    identity.validate(*maximum_items)?;
                    if !matches!(item.as_ref(), Self::Object { .. }) {
                        return Err(AiError::InvalidConfiguration(
                            "disclosure list identity requires object items".to_owned(),
                        ));
                    }
                }
                item.validate(depth + 1)
            }
        }
    }
}

/// Fingerprint-bound disclosure contract for one exact tool projection.
///
/// Fields are private so every instance is constructed through a validated
/// constructor ([`Self::new`], [`Self::from_verified_parts`], or `Deserialize`)
/// and cannot be mutated out of sync with its canonical fingerprint:
///
/// ```compile_fail,E0451
/// use graphql_orm_ai_tool_profiles::{
///     AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape, DataClassification,
/// };
///
/// let _forged = AiDisclosureSchema {
///     version: "forged-v1".to_owned(),
///     root: AiDisclosureShape::scalar(AiDisclosureRule::exportable(DataClassification::Public)),
///     fingerprint: "0".repeat(64),
/// };
/// ```
///
/// Direct field mutation is also prevented at compile time:
///
/// ```compile_fail,E0616
/// use graphql_orm_ai_tool_profiles::{
///     AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape, DataClassification,
/// };
///
/// let mut schema = AiDisclosureSchema::new(
///     "v1",
///     AiDisclosureShape::scalar(AiDisclosureRule::exportable(DataClassification::Public)),
/// )
/// .unwrap();
/// schema.version = "tampered".to_owned();
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AiDisclosureSchema {
    /// Host-controlled immutable schema version.
    version: String,
    /// Exact recursive projection shape.
    root: AiDisclosureShape,
    /// Stable fingerprint over the complete versioned schema.
    fingerprint: String,
}

#[derive(Deserialize)]
struct RawAiDisclosureSchema {
    version: String,
    root: AiDisclosureShape,
    fingerprint: String,
}

#[derive(Serialize)]
struct CanonicalDisclosureSchema<'a> {
    version: &'a str,
    root: &'a AiDisclosureShape,
    fingerprint: &'a str,
}

impl<'de> Deserialize<'de> for AiDisclosureSchema {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawAiDisclosureSchema::deserialize(deserializer)?;
        Self::from_verified_parts(raw.version, raw.root, &raw.fingerprint)
            .map_err(|_| serde::de::Error::custom("disclosure schema is invalid"))
    }
}

impl AiDisclosureSchema {
    /// Creates and fingerprints a validated static disclosure schema.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for an empty version, invalid
    /// field name, zero list bound, or excessive schema nesting.
    pub fn new(version: impl Into<String>, root: AiDisclosureShape) -> Result<Self, AiError> {
        let version = version.into();
        if version.trim().is_empty() {
            return Err(AiError::InvalidConfiguration(
                "disclosure schema version must not be empty".to_owned(),
            ));
        }
        root.validate(0)?;
        let mut schema = Self {
            version,
            root,
            fingerprint: String::new(),
        };
        schema.refresh_fingerprint();
        Ok(schema)
    }

    /// Creates a validated static disclosure schema and verifies that its
    /// canonical SHA-256 fingerprint matches `expected_fingerprint`.
    ///
    /// Use this when reconstructing a schema alongside a pinned fingerprint
    /// (for example from a manifest or storage boundary).
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when `version` is empty,
    /// `root` fails shape validation, or `expected_fingerprint` does not match
    /// the canonical fingerprint of `(version, root)`.
    pub fn from_verified_parts(
        version: impl Into<String>,
        root: AiDisclosureShape,
        expected_fingerprint: impl AsRef<str>,
    ) -> Result<Self, AiError> {
        let schema = Self::new(version, root)?;
        if schema.fingerprint != expected_fingerprint.as_ref() {
            return Err(AiError::InvalidConfiguration(
                "disclosure schema fingerprint does not match its canonical shape".to_owned(),
            ));
        }
        Ok(schema)
    }

    /// Returns the host-controlled immutable schema version.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Returns the exact recursive projection shape.
    pub fn root(&self) -> &AiDisclosureShape {
        &self.root
    }

    /// Returns the stable canonical SHA-256 fingerprint over `(version, root)`.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Validates the schema version, recursive shape invariants, and
    /// fingerprint binding.
    ///
    /// Every instance constructed via [`Self::new`],
    /// [`Self::from_verified_parts`], or `Deserialize` already satisfies these
    /// invariants because the struct fields are private and immutable. This
    /// method remains available as an explicit defense-in-depth check.
    ///
    /// This verifies internal integrity of the disclosure contract; it does
    /// not prove that the schema matches a particular GraphQL operation or
    /// authorization policy.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when any version, shape, or
    /// fingerprint invariant fails.
    pub fn validate(&self) -> Result<(), AiError> {
        if self.version.trim().is_empty() {
            return Err(AiError::InvalidConfiguration(
                "disclosure schema version must not be empty".to_owned(),
            ));
        }
        self.root.validate(0)?;
        if self.fingerprint != self.computed_fingerprint() {
            return Err(AiError::InvalidConfiguration(
                "disclosure schema fingerprint does not match its canonical shape".to_owned(),
            ));
        }
        Ok(())
    }

    /// Evaluates an exact JSON result against the static shape.
    ///
    /// # Errors
    ///
    /// Returns a fail-closed error for an invalid or tampered schema, unknown
    /// fields, shape mismatches, oversized lists, or any selected `NeverExport`
    /// node.
    pub fn evaluate(
        &self,
        value: &serde_json::Value,
    ) -> Result<AiDisclosureEvaluation, AiDisclosureError> {
        self.validate()
            .map_err(|_| AiDisclosureError::InvalidSchema)?;
        evaluate_node(value, &self.root, 0)
    }

    /// Returns the checked worst-case record count for an application GraphQL
    /// result envelope.
    ///
    /// The disclosure root and its one selected GraphQL root field are
    /// transport envelopes and do not count. Each object or scalar result row
    /// below that field counts once. List entries count as records, sibling
    /// collections add, and nested collection fanout multiplies. `None`
    /// reports arithmetic overflow or an ambiguous envelope shape.
    pub fn maximum_graphql_record_count(&self) -> Option<u64> {
        let AiDisclosureShape::Object { fields, .. } = &self.root else {
            return None;
        };
        if fields.len() != 1 {
            return None;
        }
        let result = fields.values().next()?;
        maximum_record_count(result)
    }

    /// Evaluates a GraphQL result and enforces an exact total record ceiling.
    ///
    /// # Errors
    ///
    /// Returns a fail-closed error for the ordinary disclosure failures, an
    /// ambiguous GraphQL envelope, arithmetic overflow, or a total record
    /// count above `maximum_records`.
    pub fn evaluate_graphql_with_record_limit(
        &self,
        value: &serde_json::Value,
        maximum_records: u32,
    ) -> Result<AiDisclosureEvaluation, AiDisclosureError> {
        if maximum_records == 0 {
            return Err(AiDisclosureError::RecordLimitExceeded);
        }
        let evaluation = self.evaluate(value)?;
        let object = value.as_object().ok_or(AiDisclosureError::ShapeMismatch)?;
        let AiDisclosureShape::Object { fields, .. } = &self.root else {
            return Err(AiDisclosureError::ShapeMismatch);
        };
        if fields.len() != 1 {
            return Err(AiDisclosureError::ShapeMismatch);
        }
        let (field_name, result_shape) = fields
            .iter()
            .next()
            .ok_or(AiDisclosureError::ShapeMismatch)?;
        let result = object
            .get(field_name)
            .ok_or(AiDisclosureError::ShapeMismatch)?;
        let actual = actual_record_count(result, result_shape, 0)?;
        if actual > u64::from(maximum_records) {
            return Err(AiDisclosureError::RecordLimitExceeded);
        }
        Ok(evaluation)
    }

    /// Returns the greatest explicit list-cardinality bound in the schema.
    #[doc(hidden)]
    pub fn maximum_list_bound(&self) -> u32 {
        maximum_list_bound(&self.root)
    }

    fn computed_fingerprint(&self) -> String {
        let encoded = serde_json::to_vec(&CanonicalDisclosureSchema {
            version: &self.version,
            root: &self.root,
            fingerprint: "",
        })
        .expect("AiDisclosureSchema consists only of serializable values");
        hex::encode(Sha256::digest(encoded))
    }

    fn refresh_fingerprint(&mut self) {
        self.fingerprint = self.computed_fingerprint();
    }
}

fn maximum_list_bound(shape: &AiDisclosureShape) -> u32 {
    match shape {
        AiDisclosureShape::Scalar { .. } => 0,
        AiDisclosureShape::Object { fields, .. } => {
            fields.values().map(maximum_list_bound).max().unwrap_or(0)
        }
        AiDisclosureShape::List {
            maximum_items,
            item,
            ..
        } => (*maximum_items).max(maximum_list_bound(item)),
    }
}

fn maximum_record_count(shape: &AiDisclosureShape) -> Option<u64> {
    match shape {
        AiDisclosureShape::Scalar { .. } => Some(1),
        AiDisclosureShape::Object { fields, .. } => {
            fields.values().try_fold(1_u64, |total, field| {
                total.checked_add(maximum_nested_record_count(field)?)
            })
        }
        AiDisclosureShape::List {
            maximum_items,
            item,
            ..
        } => u64::from(*maximum_items).checked_mul(maximum_record_count(item)?),
    }
}

fn maximum_nested_record_count(shape: &AiDisclosureShape) -> Option<u64> {
    match shape {
        AiDisclosureShape::Scalar { .. } => Some(0),
        AiDisclosureShape::Object { .. } | AiDisclosureShape::List { .. } => {
            maximum_record_count(shape)
        }
    }
}

/// Safe summary produced after a result conforms to its static disclosure schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiDisclosureEvaluation {
    /// Highest effective static classification in the selected result.
    pub maximum_classification: DataClassification,
    /// Number of selected JSON nodes checked against server-owned metadata.
    pub selected_node_count: u64,
}

impl AiDisclosureEvaluation {
    /// Applies a runtime classification that may only tighten the static result.
    pub fn tighten(self, runtime_minimum: DataClassification) -> Self {
        Self {
            maximum_classification: self.maximum_classification.max(runtime_minimum),
            selected_node_count: self.selected_node_count,
        }
    }
}

/// Fail-closed disclosure validation error with no result content.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum AiDisclosureError {
    /// A selected node is structurally forbidden from model/provider disclosure.
    #[error("tool result contains a non-exportable field")]
    NeverExport,
    /// A result object contains a field absent from server-owned metadata.
    #[error("tool result contains an unknown field")]
    UnknownField,
    /// A result node does not match the registered projection shape.
    #[error("tool result does not match its disclosure schema")]
    ShapeMismatch,
    /// A result list exceeds its registered model-visible item bound.
    #[error("tool result exceeds its disclosure list bound")]
    ListLimitExceeded,
    /// A result list does not contain the exact server-selected identities.
    #[error("tool result identity does not match its compiled operation")]
    IdentityMismatch,
    /// The complete result contains more records than its exact descriptor
    /// budget, including sibling and nested collections.
    #[error("tool result exceeds its total record bound")]
    RecordLimitExceeded,
    /// The disclosure schema failed shape or fingerprint integrity checks.
    #[error("tool disclosure schema is invalid")]
    InvalidSchema,
}

fn evaluate_node(
    value: &serde_json::Value,
    shape: &AiDisclosureShape,
    depth: usize,
) -> Result<AiDisclosureEvaluation, AiDisclosureError> {
    if depth > MAXIMUM_DISCLOSURE_SCHEMA_DEPTH {
        return Err(AiDisclosureError::ShapeMismatch);
    }

    let rule = match shape {
        AiDisclosureShape::Scalar { rule }
        | AiDisclosureShape::Object { rule, .. }
        | AiDisclosureShape::List { rule, .. } => *rule,
    };
    if rule.disposition == AiDisclosureDisposition::NeverExport {
        return Err(AiDisclosureError::NeverExport);
    }

    let mut evaluation = AiDisclosureEvaluation {
        maximum_classification: rule.classification,
        selected_node_count: 1,
    };
    if value.is_null() {
        return Ok(evaluation);
    }

    match shape {
        AiDisclosureShape::Scalar { .. } => {
            if value.is_string() || value.is_number() || value.is_boolean() {
                Ok(evaluation)
            } else {
                Err(AiDisclosureError::ShapeMismatch)
            }
        }
        AiDisclosureShape::Object { fields, .. } => {
            let object = value.as_object().ok_or(AiDisclosureError::ShapeMismatch)?;
            for (field, field_value) in object {
                let field_shape = fields.get(field).ok_or(AiDisclosureError::UnknownField)?;
                merge_evaluation(
                    &mut evaluation,
                    evaluate_node(field_value, field_shape, depth + 1)?,
                );
            }
            Ok(evaluation)
        }
        AiDisclosureShape::List {
            maximum_items,
            identity,
            item,
            ..
        } => {
            let list = value.as_array().ok_or(AiDisclosureError::ShapeMismatch)?;
            if list.len() > *maximum_items as usize {
                return Err(AiDisclosureError::ListLimitExceeded);
            }
            if let Some(identity) = identity {
                validate_list_identity(list, identity)?;
            }
            for item_value in list {
                merge_evaluation(&mut evaluation, evaluate_node(item_value, item, depth + 1)?);
            }
            Ok(evaluation)
        }
    }
}

fn validate_list_identity(
    list: &[serde_json::Value],
    identity: &AiDisclosureListIdentity,
) -> Result<(), AiDisclosureError> {
    if list.len() != identity.expected.len() {
        return Err(AiDisclosureError::IdentityMismatch);
    }
    for (item, expected) in list.iter().zip(identity.expected.iter()) {
        let object = item
            .as_object()
            .ok_or(AiDisclosureError::IdentityMismatch)?;
        for (field, expected) in identity.fields.iter().zip(expected.iter()) {
            if object.get(field) != Some(expected) {
                return Err(AiDisclosureError::IdentityMismatch);
            }
        }
    }
    Ok(())
}

fn merge_evaluation(target: &mut AiDisclosureEvaluation, source: AiDisclosureEvaluation) {
    target.maximum_classification = target
        .maximum_classification
        .max(source.maximum_classification);
    target.selected_node_count = target
        .selected_node_count
        .saturating_add(source.selected_node_count);
}

fn actual_record_count(
    value: &serde_json::Value,
    shape: &AiDisclosureShape,
    depth: usize,
) -> Result<u64, AiDisclosureError> {
    if depth > MAXIMUM_DISCLOSURE_SCHEMA_DEPTH {
        return Err(AiDisclosureError::ShapeMismatch);
    }
    if value.is_null() {
        return Ok(0);
    }
    match shape {
        AiDisclosureShape::Scalar { .. } => Ok(1),
        AiDisclosureShape::Object { fields, .. } => {
            let object = value.as_object().ok_or(AiDisclosureError::ShapeMismatch)?;
            object.iter().try_fold(1_u64, |total, (name, value)| {
                let shape = fields.get(name).ok_or(AiDisclosureError::UnknownField)?;
                total
                    .checked_add(actual_nested_record_count(value, shape, depth + 1)?)
                    .ok_or(AiDisclosureError::RecordLimitExceeded)
            })
        }
        AiDisclosureShape::List {
            maximum_items,
            item,
            ..
        } => {
            let list = value.as_array().ok_or(AiDisclosureError::ShapeMismatch)?;
            if list.len() > *maximum_items as usize {
                return Err(AiDisclosureError::ListLimitExceeded);
            }
            list.iter().try_fold(0_u64, |total, value| {
                total
                    .checked_add(actual_record_count(value, item, depth + 1)?)
                    .ok_or(AiDisclosureError::RecordLimitExceeded)
            })
        }
    }
}

fn actual_nested_record_count(
    value: &serde_json::Value,
    shape: &AiDisclosureShape,
    depth: usize,
) -> Result<u64, AiDisclosureError> {
    match shape {
        AiDisclosureShape::Scalar { .. } => Ok(0),
        AiDisclosureShape::Object { .. } | AiDisclosureShape::List { .. } => {
            actual_record_count(value, shape, depth)
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rule() -> AiDisclosureRule {
        AiDisclosureRule::exportable(DataClassification::Internal)
    }

    fn record() -> AiDisclosureShape {
        AiDisclosureShape::object(
            rule(),
            [("id".to_owned(), AiDisclosureShape::scalar(rule()))],
        )
    }

    fn schema(result: AiDisclosureShape) -> AiDisclosureSchema {
        AiDisclosureSchema::new(
            "records-v1",
            AiDisclosureShape::object(rule(), [("Records".to_owned(), result)]),
        )
        .expect("test disclosure")
    }

    #[test]
    fn sibling_lists_add_at_the_total_record_boundary() {
        let schema = schema(AiDisclosureShape::object(
            rule(),
            [
                ("id".to_owned(), AiDisclosureShape::scalar(rule())),
                (
                    "left".to_owned(),
                    AiDisclosureShape::list(rule(), 2, record()),
                ),
                (
                    "right".to_owned(),
                    AiDisclosureShape::list(rule(), 3, record()),
                ),
            ],
        ));
        assert_eq!(schema.maximum_graphql_record_count(), Some(6));
        let result = json!({
            "Records": {
                "id": "root",
                "left": [{"id":"l1"}, {"id":"l2"}],
                "right": [{"id":"r1"}, {"id":"r2"}, {"id":"r3"}]
            }
        });
        assert!(
            schema
                .evaluate_graphql_with_record_limit(&result, 6)
                .is_ok()
        );
        assert_eq!(
            schema.evaluate_graphql_with_record_limit(&result, 5),
            Err(AiDisclosureError::RecordLimitExceeded)
        );
    }

    #[test]
    fn nested_lists_multiply_at_the_total_record_boundary() {
        let nested = AiDisclosureShape::object(
            rule(),
            [
                ("id".to_owned(), AiDisclosureShape::scalar(rule())),
                (
                    "children".to_owned(),
                    AiDisclosureShape::list(rule(), 3, record()),
                ),
            ],
        );
        let schema = schema(AiDisclosureShape::list(rule(), 2, nested));
        assert_eq!(schema.maximum_graphql_record_count(), Some(8));
        let result = json!({
            "Records": [
                {"id":"p1", "children":[{"id":"1"},{"id":"2"},{"id":"3"}]},
                {"id":"p2", "children":[{"id":"4"},{"id":"5"},{"id":"6"}]}
            ]
        });
        assert!(
            schema
                .evaluate_graphql_with_record_limit(&result, 8)
                .is_ok()
        );
        assert_eq!(
            schema.evaluate_graphql_with_record_limit(&result, 7),
            Err(AiDisclosureError::RecordLimitExceeded)
        );
    }

    #[test]
    fn scalar_list_items_count_as_records_but_object_fields_do_not() {
        let schema = schema(AiDisclosureShape::list(
            rule(),
            3,
            AiDisclosureShape::scalar(rule()),
        ));
        assert_eq!(schema.maximum_graphql_record_count(), Some(3));
        assert!(
            schema
                .evaluate_graphql_with_record_limit(&json!({"Records":["a", "b", "c"]}), 3)
                .is_ok()
        );
    }

    #[test]
    fn exact_list_identities_are_fingerprint_bound_and_fail_closed() {
        let item = AiDisclosureShape::object(
            rule(),
            [
                ("field".to_owned(), AiDisclosureShape::scalar(rule())),
                ("operator".to_owned(), AiDisclosureShape::scalar(rule())),
            ],
        );
        let exact = schema(AiDisclosureShape::list_with_identity(
            rule(),
            2,
            item.clone(),
            AiDisclosureListIdentity::exact(
                ["field".to_owned(), "operator".to_owned()],
                [vec![json!("amount"), json!("SUM")]],
            ),
        ));
        let changed = schema(AiDisclosureShape::list_with_identity(
            rule(),
            2,
            item,
            AiDisclosureListIdentity::exact(
                ["field".to_owned(), "operator".to_owned()],
                [vec![json!("amount"), json!("MAX")]],
            ),
        ));
        assert_ne!(exact.fingerprint, changed.fingerprint);
        exact
            .evaluate(&json!({"Records":[{"field":"amount","operator":"SUM"}]}))
            .expect("exact identity discloses");
        assert_eq!(
            exact.evaluate(&json!({"Records":[{"field":"amount","operator":"MAX"}]})),
            Err(AiDisclosureError::IdentityMismatch)
        );

        let invalid = AiDisclosureShape::list_with_identity(
            rule(),
            1,
            record(),
            AiDisclosureListIdentity::exact(
                ["id".to_owned(), "id".to_owned()],
                [vec![json!("one"), json!("one")]],
            ),
        );
        assert!(matches!(
            AiDisclosureSchema::new("invalid-v1", invalid),
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn tampered_deserialized_disclosure_schema_is_refused() {
        let original = schema(AiDisclosureShape::object(
            rule(),
            [
                ("id".to_owned(), AiDisclosureShape::scalar(rule())),
                (
                    "secret".to_owned(),
                    AiDisclosureShape::scalar(AiDisclosureRule::never_export(
                        DataClassification::Secret,
                    )),
                ),
            ],
        ));
        let valid_json = serde_json::to_string(&original).expect("schema serializes");
        let roundtrip: AiDisclosureSchema =
            serde_json::from_str(&valid_json).expect("valid schema deserializes");
        assert_eq!(roundtrip, original);

        // 1. Flip NeverExport -> Exportable while keeping the original fingerprint.
        let mut flipped = serde_json::to_value(&original).expect("schema to value");
        flipped["root"]["fields"]["Records"]["fields"]["secret"]["rule"]["disposition"] =
            json!("exportable");
        assert!(
            serde_json::from_value::<AiDisclosureSchema>(flipped).is_err(),
            "flipped disposition with stale fingerprint must fail deserialization"
        );

        // 2. Inject an introspection field while keeping the original fingerprint.
        let mut introspection = serde_json::to_value(&original).expect("schema to value");
        introspection["root"]["fields"]["__typename"] = json!({
            "shape": "scalar",
            "rule": { "classification": "public", "disposition": "exportable" }
        });
        assert!(
            serde_json::from_value::<AiDisclosureSchema>(introspection).is_err(),
            "introspection field injection must fail deserialization"
        );

        // 3. Inject a zero list bound while keeping the original fingerprint.
        let mut zero_list = serde_json::to_value(&original).expect("schema to value");
        zero_list["root"]["fields"]["Records"] = json!({
            "shape": "list",
            "rule": { "classification": "internal", "disposition": "exportable" },
            "maximum_items": 0,
            "item": {
                "shape": "scalar",
                "rule": { "classification": "internal", "disposition": "exportable" }
            }
        });
        assert!(
            serde_json::from_value::<AiDisclosureSchema>(zero_list).is_err(),
            "zero list bound must fail deserialization"
        );

        // 4. Excessive nesting depth must fail deserialization even with a forged fingerprint.
        let mut deep = AiDisclosureShape::scalar(rule());
        for _ in 0..=MAXIMUM_DISCLOSURE_SCHEMA_DEPTH {
            deep = AiDisclosureShape::object(rule(), [("n".to_owned(), deep)]);
        }
        let mut forged = AiDisclosureSchema {
            version: "deep-v1".to_owned(),
            root: deep,
            fingerprint: String::new(),
        };
        forged.refresh_fingerprint();
        let deep_json = serde_json::to_value(&forged).expect("deep schema to value");
        assert!(
            serde_json::from_value::<AiDisclosureSchema>(deep_json).is_err(),
            "excessive schema depth must fail deserialization"
        );

        // 5. Empty version must fail deserialization.
        let mut empty_version = serde_json::to_value(&original).expect("schema to value");
        empty_version["version"] = json!("   ");
        assert!(
            serde_json::from_value::<AiDisclosureSchema>(empty_version).is_err(),
            "empty version must fail deserialization"
        );

        // 6. Mutating a constructed schema in-memory must fail validate() and evaluate().
        let mut mutated = original;
        if let AiDisclosureShape::Object { fields, .. } = &mut mutated.root
            && let Some(AiDisclosureShape::Object { fields: record, .. }) =
                fields.get_mut("Records")
        {
            record.insert("secret".to_owned(), AiDisclosureShape::scalar(rule()));
        }
        assert!(matches!(
            mutated.validate(),
            Err(AiError::InvalidConfiguration(_))
        ));
        assert_eq!(
            mutated.evaluate(&json!({"Records": {"id": "1", "secret": "leaked"}})),
            Err(AiDisclosureError::InvalidSchema)
        );
    }

    #[test]
    fn validated_constructors_and_accessors_enforce_invariants() {
        let root = AiDisclosureShape::object(rule(), [("Records".to_owned(), record())]);
        let built =
            AiDisclosureSchema::new("records-v2", root.clone()).expect("valid schema should build");
        assert_eq!(built.version(), "records-v2");
        assert_eq!(built.root(), &root);
        assert_eq!(built.fingerprint().len(), 64);

        let verified = AiDisclosureSchema::from_verified_parts(
            "records-v2",
            root.clone(),
            built.fingerprint(),
        )
        .expect("matching fingerprint should verify");
        assert_eq!(verified, built);

        assert!(matches!(
            AiDisclosureSchema::from_verified_parts("records-v2", root.clone(), "0".repeat(64)),
            Err(AiError::InvalidConfiguration(_))
        ));
        assert!(matches!(
            AiDisclosureSchema::from_verified_parts("   ", root, built.fingerprint()),
            Err(AiError::InvalidConfiguration(_))
        ));
    }
}
