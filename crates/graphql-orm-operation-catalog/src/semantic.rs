//! Canonical public GraphQL semantic metadata.

use std::any::TypeId;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry};

use serde::{Deserialize, Serialize};

use crate::{
    GeneratedGraphqlOperationCategory, GraphqlOperationCatalog, GraphqlOperationCatalogError,
    GraphqlOperationKind, GraphqlScopeMatchingMode,
};

mod client;
pub use client::*;
mod compact;
mod resolvers;
pub use resolvers::*;
mod type_ref;

/// Current semantic-catalogue wire version.
pub const GRAPHQL_SEMANTIC_CATALOG_VERSION: u16 = 3;

/// Router descriptor extension carrying a canonical semantic catalogue.
pub const GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME: &str = "graphql-orm.semantic-catalog";

/// Stable semantic-catalogue fingerprint algorithm.
pub const GRAPHQL_SEMANTIC_FINGERPRINT_ALGORITHM: &str =
    "graphql-orm-semantic-canonical-json-sha256-v2";

const MAXIMUM_DESCRIPTION_BYTES: usize = 1_024;
const ENTITY_CONFLICT: &str = "conflicting semantic entity declarations";
const HIDDEN_MEMBER_CONFLICT: &str = "conflicting generated undisclosed input contracts";
const MAXIMUM_ENTITIES: usize = 4_096;
const MAXIMUM_FIELDS_PER_ENTITY: usize = 2_048;
const MAXIMUM_OPERATIONS: usize = 8_192;
const MAXIMUM_ARGUMENTS: usize = 256;
const MAXIMUM_TYPE_LIST_DEPTH: usize = 16;
/// Maximum ordered label fields of one semantic entity.
pub const GRAPHQL_SEMANTIC_MAXIMUM_LABEL_FIELDS: usize = 4;

/// Stable validation error for canonical semantic metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphqlSemanticError {
    message: &'static str,
    operation_catalog_error: Option<GraphqlOperationCatalogError>,
    entity_conflict: Option<Box<str>>,
}

impl GraphqlSemanticError {
    fn new(message: &'static str) -> Self {
        Self {
            message,
            operation_catalog_error: None,
            entity_conflict: None,
        }
    }

    fn entity_conflict(message: &'static str, conflict: String) -> Self {
        Self {
            entity_conflict: Some(conflict.into_boxed_str()),
            ..Self::new(message)
        }
    }

    /// Returns a bounded, content-free diagnostic category.
    pub const fn message(&self) -> &'static str {
        self.message
    }
}

impl std::fmt::Display for GraphqlSemanticError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message)?;
        if let Some(error) = &self.operation_catalog_error {
            write!(formatter, ": {error}")?;
        }
        if let Some(conflict) = &self.entity_conflict {
            write!(formatter, ": {conflict}")?;
        }
        Ok(())
    }
}

impl From<GraphqlOperationCatalogError> for GraphqlSemanticError {
    fn from(error: GraphqlOperationCatalogError) -> Self {
        Self {
            message: "duplicate entity identity in operation catalogue",
            operation_catalog_error: Some(error),
            entity_conflict: None,
        }
    }
}

impl std::error::Error for GraphqlSemanticError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.operation_catalog_error
            .as_ref()
            .map(|error| error as &dyn std::error::Error)
    }
}

/// Portable aggregate operator advertised by public field metadata.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GraphqlAggregateOperator {
    /// Count matching rows or non-null values according to the aggregate input.
    Count,
    /// Minimum non-null value.
    Min,
    /// Maximum non-null value.
    Max,
    /// Sum non-null numeric values.
    Sum,
}

/// Portable result family for one aggregate expression.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GraphqlAggregateValueKind {
    /// Non-negative row or value count.
    Count,
    /// Widened integral value with checked conversion.
    Integral,
    /// Exact fixed-precision decimal value.
    Decimal,
    /// Floating-point value.
    Floating,
    /// Comparable text value, available to minimum and maximum only.
    Text,
}

/// Closed filter operator advertised for one public field.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GraphqlSemanticFilterOperator {
    /// Equality.
    Equal,
    /// Inequality.
    NotEqual,
    /// Membership in a bounded list.
    In,
    /// Less-than comparison.
    LessThan,
    /// Less-than-or-equal comparison.
    LessThanOrEqual,
    /// Greater-than comparison.
    GreaterThan,
    /// Greater-than-or-equal comparison.
    GreaterThanOrEqual,
    /// Bounded substring containment.
    Contains,
    /// Prefix match.
    StartsWith,
    /// Suffix match.
    EndsWith,
    /// Inclusive two-value range.
    Between,
    /// Null-state predicate.
    IsNull,
    /// Timestamp is before the start of today.
    InPast,
    /// Timestamp is at or after the start of tomorrow.
    InFuture,
    /// Timestamp is within today's half-open calendar range.
    IsToday,
    /// Positive bounded calendar span ending with today.
    RecentDays,
    /// Positive bounded calendar span beginning with today.
    WithinDays,
    /// Inclusive lower bound at a signed day offset from today.
    GteRelative,
    /// Inclusive calendar-date upper bound at a signed day offset from today.
    LteRelative,
    /// Non-membership in a typed list.
    NotIn,
    /// String similarity through a closed value input.
    Similar,
    /// Spatial equality.
    SpatialEquals,
    /// Spatial disjointness.
    SpatialDisjoint,
    /// Spatial intersection.
    SpatialIntersects,
    /// Spatial touching.
    SpatialTouches,
    /// Spatial crossing.
    SpatialCrosses,
    /// Spatial containment by the operand.
    SpatialWithin,
    /// Spatial containment of the operand.
    SpatialContains,
    /// Spatial overlap.
    SpatialOverlaps,
}

/// Model-neutral classification inherited by a public semantic field.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GraphqlSemanticClassification {
    /// Public information.
    Public,
    /// Internal application information.
    #[default]
    Internal,
    /// Confidential user or tenant information.
    Confidential,
    /// Highly restricted information.
    Restricted,
    /// Credentials, keys, or equivalent secret material.
    Secret,
}

/// Whether a semantic field may participate in an external-provider projection.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlSemanticExport {
    /// Export is structurally possible, subject to current disclosure policy.
    Exportable,
    /// The field must never cross the resolver/provider boundary.
    NeverExport,
}

/// Closed disclosure metadata for one root result.
///
/// This is descriptive, fingerprinted egress metadata only. It does not
/// authorize the resolver or override entity/field disclosure rules. For an
/// object result, the effective classification is at least as restrictive as
/// every selected field and `NeverExport` remains absolute.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticResultDisclosure {
    /// Minimum classification imposed by the root result.
    pub classification: GraphqlSemanticClassification,
    /// Structural export disposition for the complete root result.
    pub export: GraphqlSemanticExport,
    /// Positive server-owned bound for a scalar/enum list result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_items: Option<u32>,
}

impl GraphqlSemanticResultDisclosure {
    /// Returns the fail-safe default for an unclassified custom scalar result.
    pub const fn fail_safe() -> Self {
        Self {
            classification: GraphqlSemanticClassification::Secret,
            export: GraphqlSemanticExport::NeverExport,
            maximum_items: None,
        }
    }

    /// Builds explicit result disclosure metadata.
    pub const fn new(
        classification: GraphqlSemanticClassification,
        export: GraphqlSemanticExport,
    ) -> Self {
        Self {
            classification,
            export,
            maximum_items: None,
        }
    }

    /// Applies a positive scalar/enum-list ceiling.
    pub const fn with_maximum_items(mut self, maximum_items: u32) -> Self {
        self.maximum_items = Some(maximum_items);
        self
    }
}

/// Public GraphQL type kind without Rust or database identity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GraphqlSemanticTypeKind {
    /// Scalar value.
    Scalar,
    /// Enum value.
    Enum,
    /// Object value.
    Object,
}

/// Closed public GraphQL type reference.
///
/// Serde encodes this as a `shape`-tagged object. Serialization and
/// deserialization accept up to 16 nested lists, matching catalogue validation.
///
/// The public variants can hold a deeper value. Dropping, cloning and comparing
/// one use constant stack space, serialization returns an error, and `Debug`
/// elides items past the limit. The type implements [`Drop`], so match by
/// reference to inspect `item`; its fields cannot be moved out of a value.
#[derive(Eq)]
pub enum GraphqlSemanticTypeRef {
    /// Named scalar, enum, or object.
    Named {
        /// Public GraphQL type name.
        name: String,
        /// Public type kind.
        kind: GraphqlSemanticTypeKind,
        /// Whether this node accepts or returns null.
        nullable: bool,
    },
    /// List with an item type and an optional server-owned ceiling.
    List {
        /// Whether the list itself may be null.
        nullable: bool,
        /// Required positive ceiling for selectable relationship collections.
        maximum_items: Option<u32>,
        /// Public item type.
        item: Box<GraphqlSemanticTypeRef>,
    },
}

impl GraphqlSemanticTypeRef {
    /// Builds a named public type reference.
    pub fn named(name: impl Into<String>, kind: GraphqlSemanticTypeKind, nullable: bool) -> Self {
        Self::Named {
            name: name.into(),
            kind,
            nullable,
        }
    }

    /// Builds a list reference.
    pub fn list(nullable: bool, maximum_items: Option<u32>, item: Self) -> Self {
        Self::List {
            nullable,
            maximum_items,
            item: Box::new(item),
        }
    }

    fn leaf_kind(&self) -> Option<GraphqlSemanticTypeKind> {
        let mut current = self;
        loop {
            match current {
                Self::Named { kind, .. } => return Some(*kind),
                Self::List { item, .. } => current = item,
            }
        }
    }

    fn is_list(&self) -> bool {
        matches!(self, Self::List { .. })
    }

    fn set_leaf_kind(&mut self, replacement: GraphqlSemanticTypeKind) {
        let mut current = self;
        loop {
            match current {
                Self::Named { kind, .. } => {
                    *kind = replacement;
                    return;
                }
                Self::List { item, .. } => current = item,
            }
        }
    }

    fn validate(&self, mut depth: usize) -> Result<(), GraphqlSemanticError> {
        let mut current = self;
        loop {
            if depth > MAXIMUM_TYPE_LIST_DEPTH {
                return Err(GraphqlSemanticError::new(type_ref::NESTING_INVALID));
            }
            match current {
                Self::Named { name, .. } if !valid_graphql_name(name) => {
                    return Err(GraphqlSemanticError::new("semantic type name is invalid"));
                }
                Self::Named { .. } => return Ok(()),
                Self::List {
                    maximum_items,
                    item,
                    ..
                } => {
                    if maximum_items.is_some_and(|limit| limit == 0) {
                        return Err(GraphqlSemanticError::new("semantic list bound is invalid"));
                    }
                    current = item;
                    depth += 1;
                }
            }
        }
    }
}

/// Public relationship cardinality.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlSemanticRelationshipCardinality {
    /// At most one related object.
    One,
    /// A bounded collection of related objects.
    Many,
}

/// Closed contract for how a Many relationship enforces its item ceiling.
///
/// This is descriptive, fingerprinted catalogue metadata. It does not
/// authorize a resolver, override row/field policy, or invent a GraphQL
/// argument. Execution must honor the stored mode instead of inferring it
/// from a field name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum GraphqlSemanticCollectionBound {
    /// The maximum is enforced by one unique typed GraphQL paging argument.
    Pageable {
        /// Public argument that carries the trusted page size.
        argument_name: String,
    },
    /// The maximum is guaranteed by the resolver and has no caller-controlled
    /// paging argument.
    ServerFixed {
        /// Authoritative positive item ceiling.
        maximum_items: u32,
    },
}

impl GraphqlSemanticCollectionBound {
    /// Creates a pageable bound for one named paging argument.
    pub fn pageable(argument_name: impl Into<String>) -> Self {
        Self::Pageable {
            argument_name: argument_name.into(),
        }
    }

    /// Creates a resolver-owned fixed ceiling.
    pub const fn server_fixed(maximum_items: u32) -> Self {
        Self::ServerFixed { maximum_items }
    }

    /// Returns the pageable argument name when this bound is pageable.
    pub fn page_argument_name(&self) -> Option<&str> {
        match self {
            Self::Pageable { argument_name } => Some(argument_name.as_str()),
            Self::ServerFixed { .. } => None,
        }
    }

    /// Returns the authoritative fixed ceiling when the resolver owns it.
    pub const fn server_fixed_maximum(&self) -> Option<u32> {
        match self {
            Self::ServerFixed { maximum_items } => Some(*maximum_items),
            Self::Pageable { .. } => None,
        }
    }

    /// Whether the model may choose a smaller page size through the plan.
    pub const fn model_may_select_maximum(&self) -> bool {
        matches!(self, Self::Pageable { .. })
    }
}

/// One public argument in a semantic operation or relationship field.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticArgumentDescriptor {
    /// Public GraphQL argument name.
    pub graphql_name: String,
    /// Model-safe semantic description.
    pub description: String,
    /// Public GraphQL type shape.
    pub type_ref: GraphqlSemanticTypeRef,
}

/// Semantic relationship contract for one selectable field.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticRelationshipDescriptor {
    /// Public target GraphQL object name.
    pub target: String,
    /// Relationship cardinality.
    pub cardinality: GraphqlSemanticRelationshipCardinality,
    /// Typed public relationship arguments.
    pub arguments: Vec<GraphqlSemanticArgumentDescriptor>,
    /// Required collection-bound contract when [`Self::cardinality`] is Many.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_bound: Option<GraphqlSemanticCollectionBound>,
}

/// Canonical input contract for one field's selected filter implementation.
///
/// The contract declares operator authority. A finished SDL can verify its wire
/// shape but cannot supply missing authority. It does not authorize a resolver.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticFilterInputMetadata {
    /// Exact owning Where property type, including nullability.
    pub type_ref: GraphqlSemanticTypeRef,
    /// Non-null scalar/enum value (or byte-list value) of this implementation.
    pub value_type: GraphqlSemanticTypeRef,
    /// Operators in canonical wire-name order.
    pub operators: Vec<GraphqlSemanticFilterInputOperator>,
    /// Closed operator-owned auxiliary input objects, ordered by name.
    pub input_objects: Vec<GraphqlSemanticFilterOperandObject>,
}

/// One canonical operator and its exact typed wire operand.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticFilterInputOperator {
    /// Exact GraphQL member name, using a supported canonical spelling.
    pub graphql_name: String,
    /// Semantic meaning, independently declared by the producer.
    pub operator: GraphqlSemanticFilterOperator,
    /// Exact operand type, including every list and nullability wrapper.
    pub operand_type: GraphqlSemanticTypeRef,
}

/// An input object owned only by a known structured filter operator.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticFilterOperandObject {
    /// Exact GraphQL input-object name.
    pub graphql_name: String,
    /// Complete closed field set in canonical name order, with no defaults.
    pub fields: Vec<GraphqlSemanticArgumentDescriptor>,
}

impl GraphqlSemanticFilterInputMetadata {
    /// Builds and normalizes a producer-owned filter contract.
    ///
    /// # Errors
    /// Returns an error for an unknown, ambiguous, excessive or untyped grammar.
    pub fn new(
        type_ref: GraphqlSemanticTypeRef,
        value_type: GraphqlSemanticTypeRef,
        operators: Vec<GraphqlSemanticFilterInputOperator>,
        input_objects: Vec<GraphqlSemanticFilterOperandObject>,
    ) -> Result<Self, GraphqlSemanticError> {
        let mut input = Self {
            type_ref,
            value_type,
            operators,
            input_objects,
        };
        input.normalize();
        input.validate()?;
        Ok(input)
    }

    fn normalize(&mut self) {
        self.operators
            .sort_by(|a, b| a.graphql_name.cmp(&b.graphql_name));
        self.input_objects
            .sort_by(|a, b| a.graphql_name.cmp(&b.graphql_name));
        for object in &mut self.input_objects {
            object
                .fields
                .sort_by(|a, b| a.graphql_name.cmp(&b.graphql_name));
        }
    }

    /// Validates the complete closed operator grammar without normalizing it.
    ///
    /// # Errors
    /// Rejects noncanonical order, unknown properties/operators, object-valued
    /// scalar operators, wrong structures, cycles and unused auxiliary types.
    pub fn validate(&self) -> Result<(), GraphqlSemanticError> {
        let invalid = || GraphqlSemanticError::new("semantic filter input contract is invalid");
        self.type_ref.validate(0)?;
        self.value_type.validate(0)?;
        if !matches!(
            &self.type_ref,
            GraphqlSemanticTypeRef::Named {
                kind: GraphqlSemanticTypeKind::Object,
                ..
            }
        ) || !filter_value_type(&self.value_type, 0)
            || self.operators.is_empty()
            || self.operators.len() > 32
            || self.input_objects.len() > 3
            || self
                .operators
                .windows(2)
                .any(|p| p[0].graphql_name >= p[1].graphql_name)
            || self
                .input_objects
                .windows(2)
                .any(|p| p[0].graphql_name >= p[1].graphql_name)
        {
            return Err(invalid());
        }
        let mut meanings = BTreeSet::new();
        let mut used = BTreeSet::new();
        for operator in &self.operators {
            operator.operand_type.validate(0)?;
            if !filter_operator_spelling(operator.operator, &operator.graphql_name)
                || !meanings.insert(operator.operator)
            {
                return Err(invalid());
            }
            use GraphqlSemanticFilterOperator::*;
            let expected = match operator.operator {
                Equal | NotEqual | LessThan | LessThanOrEqual | GreaterThan
                | GreaterThanOrEqual => filter_nullable(&self.value_type),
                In | NotIn => GraphqlSemanticTypeRef::list(true, None, self.value_type.clone()),
                IsNull | InPast | InFuture | IsToday => filter_scalar("Boolean", true),
                RecentDays | WithinDays => filter_scalar("Int", true),
                Contains | StartsWith | EndsWith => {
                    if self.value_type != filter_scalar("String", false) {
                        return Err(invalid());
                    }
                    filter_scalar("String", true)
                }
                SpatialEquals | SpatialDisjoint | SpatialIntersects | SpatialTouches
                | SpatialCrosses | SpatialWithin | SpatialContains | SpatialOverlaps => {
                    if !matches!(&self.value_type, GraphqlSemanticTypeRef::Named {
                        name, kind: GraphqlSemanticTypeKind::Scalar, nullable: false
                    } if matches!(name.as_str(), "JSON" | "RuntimeJson"))
                    {
                        return Err(invalid());
                    }
                    filter_nullable(&self.value_type)
                }
                Similar | Between | GteRelative | LteRelative => {
                    if self.value_type != filter_scalar("String", false) {
                        return Err(invalid());
                    }
                    let GraphqlSemanticTypeRef::Named {
                        name,
                        kind: GraphqlSemanticTypeKind::Object,
                        nullable: true,
                    } = &operator.operand_type
                    else {
                        return Err(invalid());
                    };
                    if matches!(&self.type_ref, GraphqlSemanticTypeRef::Named { name: root, .. } if root == name)
                    {
                        return Err(invalid());
                    }
                    let object = self
                        .input_objects
                        .iter()
                        .find(|o| o.graphql_name == *name)
                        .ok_or_else(invalid)?;
                    let expected_fields: &[(&str, &str)] = match operator.operator {
                        Similar => &[("value", "String")],
                        Between => &[("start", "String"), ("end", "String")],
                        GteRelative | LteRelative => &[("days", "Int")],
                        _ => return Err(invalid()),
                    };
                    if !valid_graphql_name(&object.graphql_name)
                        || object.fields.len() != expected_fields.len()
                        || object
                            .fields
                            .windows(2)
                            .any(|p| p[0].graphql_name >= p[1].graphql_name)
                        || expected_fields.iter().any(|(name, ty)| {
                            object
                                .fields
                                .iter()
                                .filter(|f| filter_spelling(&f.graphql_name, name))
                                .count()
                                != 1
                                || !object.fields.iter().any(|f| {
                                    filter_spelling(&f.graphql_name, name)
                                        && f.type_ref == filter_scalar(ty, false)
                                })
                        })
                    {
                        return Err(invalid());
                    }
                    for field in &object.fields {
                        validate_semantic_description(&field.description)?;
                    }
                    used.insert(name.as_str());
                    operator.operand_type.clone()
                }
            };
            if operator.operand_type != expected {
                return Err(invalid());
            }
            if matches!(
                operator.operator,
                InPast | InFuture | IsToday | RecentDays | WithinDays
            ) && self.value_type != filter_scalar("String", false)
            {
                return Err(invalid());
            }
        }
        if self
            .input_objects
            .iter()
            .any(|o| !used.contains(o.graphql_name.as_str()))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn filter_scalar(name: &str, nullable: bool) -> GraphqlSemanticTypeRef {
    GraphqlSemanticTypeRef::named(name, GraphqlSemanticTypeKind::Scalar, nullable)
}

fn filter_nullable(ty: &GraphqlSemanticTypeRef) -> GraphqlSemanticTypeRef {
    let mut ty = ty.clone();
    match &mut ty {
        GraphqlSemanticTypeRef::Named { nullable, .. }
        | GraphqlSemanticTypeRef::List { nullable, .. } => *nullable = true,
    }
    ty
}

fn filter_value_type(ty: &GraphqlSemanticTypeRef, depth: usize) -> bool {
    match ty {
        GraphqlSemanticTypeRef::Named {
            kind,
            nullable: false,
            ..
        } => {
            matches!(
                kind,
                GraphqlSemanticTypeKind::Scalar | GraphqlSemanticTypeKind::Enum
            )
        }
        GraphqlSemanticTypeRef::List {
            nullable: false,
            maximum_items: None,
            item,
        } if depth < 2 => filter_value_type(item, depth + 1),
        _ => false,
    }
}

fn filter_spelling(actual: &str, snake: &str) -> bool {
    let words = snake.split('_').collect::<Vec<_>>();
    let pascal = words
        .iter()
        .map(|w| format!("{}{}", w[..1].to_ascii_uppercase(), &w[1..]))
        .collect::<String>();
    let camel = format!(
        "{}{}",
        words[0],
        words
            .iter()
            .skip(1)
            .map(|w| { format!("{}{}", w[..1].to_ascii_uppercase(), &w[1..]) })
            .collect::<String>()
    );
    [
        snake.to_owned(),
        snake.to_ascii_uppercase(),
        words.concat(),
        words.concat().to_ascii_uppercase(),
        pascal,
        camel,
    ]
    .iter()
    .any(|name| name == actual)
}

fn filter_operator_spelling(operator: GraphqlSemanticFilterOperator, name: &str) -> bool {
    use GraphqlSemanticFilterOperator::*;
    let snake = match operator {
        Equal => "eq",
        NotEqual => "ne",
        In => "in_list",
        NotIn => "not_in",
        LessThan => "lt",
        LessThanOrEqual => "lte",
        GreaterThan => "gt",
        GreaterThanOrEqual => "gte",
        Contains | SpatialContains => "contains",
        StartsWith => "starts_with",
        EndsWith => "ends_with",
        Between => "between",
        IsNull => "is_null",
        InPast => "in_past",
        InFuture => "in_future",
        IsToday => "is_today",
        RecentDays => "recent_days",
        WithinDays => "within_days",
        GteRelative => "gte_relative",
        LteRelative => "lte_relative",
        Similar => "similar",
        SpatialEquals => "equals",
        SpatialDisjoint => "disjoint",
        SpatialIntersects => "intersects",
        SpatialTouches => "touches",
        SpatialCrosses => "crosses",
        SpatialWithin => "within",
        SpatialOverlaps => "overlaps",
    };
    filter_spelling(name, snake) || (operator == In && filter_spelling(name, "in"))
}

/// Canonical model- and documentation-facing public field descriptor.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticFieldMetadata {
    /// Exact public GraphQL field name.
    pub field_name: String,
    /// Model-safe semantic description.
    pub description: String,
    /// Public GraphQL type shape.
    pub type_ref: GraphqlSemanticTypeRef,
    /// Whether a closed query plan may select the field.
    pub selectable: bool,
    /// Supported filter operators.
    pub filter_operators: Vec<GraphqlSemanticFilterOperator>,
    /// Exact producer-owned filter input contract; absent only when unfilterable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_input: Option<GraphqlSemanticFilterInputMetadata>,
    /// Whether generated ordering accepts the field.
    pub sortable: bool,
    /// Whether generated grouping accepts the field.
    pub groupable: bool,
    /// Supported aggregate operators.
    pub aggregate_operators: Vec<GraphqlAggregateOperator>,
    /// Aggregate result family when aggregation is supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregate_value_kind: Option<GraphqlAggregateValueKind>,
    /// Relationship metadata when this field traverses another object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationship: Option<GraphqlSemanticRelationshipDescriptor>,
    /// Inherited minimum classification.
    pub classification: GraphqlSemanticClassification,
    /// Structural export disposition.
    pub export: GraphqlSemanticExport,
    /// Whether an authoritative field policy is present.
    pub has_field_policy: bool,
}

/// Generated input family described by host-only shape metadata.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum GraphqlGeneratedInputKind {
    /// Generated create input, also used by upsert.
    Create,
    /// Generated update input.
    Update,
    /// Entity filter input.
    Where,
    /// Ordinary entity ordering input.
    OrderBy,
    /// Keyset ordering input.
    KeysetOrderBy,
    /// Composite or runtime key input.
    Key,
    /// Runtime relationship link input.
    Links,
    /// One runtime relationship's link change.
    LinkChange,
}

/// One generated input member that remains closed to model-authored plans.
///
/// This is a trusted host assertion used only to check generated input shapes.
/// Entity serialization and public catalogue fingerprints omit this sidecar.
/// Recompose it from the producer when consuming a serialized catalogue.
/// Debug formatting redacts its names and type; consumers return diagnostics
/// to host code and do not log this contract or send it to a model.
#[derive(Clone, Eq, PartialEq)]
pub struct GraphqlGeneratedInputMember {
    /// Generated family, including create inputs reused by upsert.
    pub kind: GraphqlGeneratedInputKind,
    /// Exact generated input-object identity.
    pub input_type: String,
    /// Exact member identity in that input object.
    pub field_name: String,
    /// Exact GraphQL input type, including list and nullability structure.
    pub type_ref: GraphqlSemanticTypeRef,
    /// Whether the generated member is non-null and has no default.
    ///
    /// This contract cannot represent a non-null member with a default:
    /// validation requires `required` to be the inverse of outer nullability.
    /// Current generators do not emit such undisclosed members.
    pub required: bool,
    /// Host-only operator contract for a generated `Where` member, when
    /// supplied by the producer. Its type must match `type_ref` exactly.
    /// Absent for all other input families. Never grants model access.
    pub filter_input: Option<GraphqlSemanticFilterInputMetadata>,
}

impl std::fmt::Debug for GraphqlGeneratedInputMember {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GraphqlGeneratedInputMember")
            .finish_non_exhaustive()
    }
}

/// Canonical semantic metadata for one public entity/type.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlEntitySemanticMetadata {
    /// Public GraphQL entity/type identity.
    pub entity_name: String,
    /// Model-safe entity description.
    pub description: String,
    /// Default classification inherited by fields.
    pub default_classification: GraphqlSemanticClassification,
    /// Public fields only, in declaration order.
    pub fields: Box<[GraphqlSemanticFieldMetadata]>,
    /// Host-only contracts for generated members that are never disclosed.
    ///
    /// Omitted from serde exports/imports, SDL, router extensions and public
    /// catalogue fingerprints and equality. Producers supply this metadata in memory;
    /// serialized catalogues must be recomposed with their producer contracts
    /// before compiling capabilities that use these members.
    ///
    /// The members listed for one input object are complete. An input object
    /// that is not listed is undescribed, not free of undisclosed members.
    /// Composing equal copies therefore combines members of different input
    /// objects, and refuses copies that describe the same one differently.
    #[serde(skip)]
    pub generated_input_members: Vec<GraphqlGeneratedInputMember>,
    /// Ordered fields whose values form one human-readable label per record,
    /// for pickers, relation cells and model context. Each names a selectable,
    /// exportable, non-secret, non-list scalar or enum field of this entity. Empty when the
    /// entity declares no label; omitted from the wire and fingerprint then.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub label_fields: Vec<String>,
    /// The entity's record version field, if it declares one. Omitted from the
    /// wire and fingerprint when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_version: Option<GraphqlRecordVersionMetadata>,
}

impl PartialEq for GraphqlEntitySemanticMetadata {
    fn eq(&self, other: &Self) -> bool {
        self.entity_name == other.entity_name
            && self.description == other.description
            && self.default_classification == other.default_classification
            && self.fields == other.fields
            && self.label_fields == other.label_fields
            && self.record_version == other.record_version
    }
}

impl Eq for GraphqlEntitySemanticMetadata {}

impl std::fmt::Debug for GraphqlEntitySemanticMetadata {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GraphqlEntitySemanticMetadata")
            .field("entity_name", &self.entity_name)
            .field("description", &self.description)
            .field("default_classification", &self.default_classification)
            .field("fields", &self.fields)
            .field("label_fields", &self.label_fields)
            .field("record_version", &self.record_version)
            .finish()
    }
}

/// The field that carries an entity's optimistic-concurrency record version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlRecordVersionMetadata {
    /// Exact public GraphQL name of the declared version field, after field
    /// case selection. It names a non-list scalar field of the same entity.
    pub field: String,
    /// Who advances the version.
    pub mode: GraphqlRecordVersionMode,
}

/// Who advances an entity's record version.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlRecordVersionMode {
    /// Every generated write advances the version, and the entity also serves
    /// it as the fixed `RecordVersion` field.
    Managed,
    /// The version is only compared by `expectedVersion`; the application
    /// writes it.
    Cas,
}

/// Durability advertised by one semantically described subscription.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlSubscriptionReplayMode {
    /// Live delivery may be missed while a client or worker is disconnected.
    BestEffort,
    /// An opaque cursor and captured watermark support bounded replay followed
    /// by live delivery, including an authoritative reset-required outcome.
    ReplayThenLive,
}

/// Closed condition operator available to a bounded subscription observer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlSubscriptionConditionOperator {
    /// Exact equality with a typed fixed value.
    Equal,
    /// Inequality with a typed fixed value.
    NotEqual,
    /// Numeric or ordered-value less-than comparison.
    LessThan,
    /// Numeric or ordered-value less-than-or-equal comparison.
    LessThanOrEqual,
    /// Numeric or ordered-value greater-than comparison.
    GreaterThan,
    /// Numeric or ordered-value greater-than-or-equal comparison.
    GreaterThanOrEqual,
}

/// One selectable event field admitted into a server-validated wait condition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSubscriptionConditionField {
    /// Public event-field name.
    pub field_name: String,
    /// Closed supported operators, ordered canonically.
    pub operators: Vec<GraphqlSubscriptionConditionOperator>,
}

/// Bounded observation semantics declared beside a subscription root.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSubscriptionObservationDescriptor {
    /// Truthful delivery/replay capability.
    pub replay_mode: GraphqlSubscriptionReplayMode,
    /// Positive host-owned maximum duration of one observation, when bounded
    /// wait registration is supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_duration_seconds: Option<u32>,
    /// Positive host-owned maximum number of events examined, when bounded
    /// wait registration is supported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_events: Option<u32>,
    /// Event fields and operators permitted in a closed completion condition.
    pub condition_fields: Vec<GraphqlSubscriptionConditionField>,
}

/// Whether an operation came from generated or custom resolver metadata.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlSemanticOperationSource {
    /// Generated by the ORM: `GraphQLOperations` or runtime composition.
    Generated,
    /// Declared beside a handwritten resolver.
    Custom,
}

/// Closed AI execution classification for one public mutation root.
///
/// This is descriptive capability metadata, not authority. Resolver, tenant,
/// row, field, assurance, approval, and database policy remain authoritative
/// at execution time. Mutations default to [`Self::Prohibited`].
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AiMutationExecutionPolicy {
    /// A bounded low-consequence mutation may execute under freshly resolved
    /// ordinary application authority without a per-call human approval.
    Automatic,
    /// The exact target, arguments, preview, and authority require one
    /// expiring human approval before a single execution.
    ApprovalRequired,
    /// The mutation is absent from executable AI capabilities.
    #[default]
    Prohibited,
}

/// Canonical semantic descriptor for one public root operation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticOperationDescriptor {
    /// Root operation kind.
    pub kind: GraphqlOperationKind,
    /// Exact public GraphQL root field name.
    pub field_name: String,
    /// Generated or custom source.
    pub source: GraphqlSemanticOperationSource,
    /// Stable generated category when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_category: Option<GeneratedGraphqlOperationCategory>,
    /// Public entity identity owning a generated operation.
    ///
    /// This is a GraphQL semantic name, never a table, column, or Rust path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_entity_name: Option<String>,
    /// Model-safe operation description.
    pub description: String,
    /// Typed public arguments.
    pub arguments: Vec<GraphqlSemanticArgumentDescriptor>,
    /// Public result type shape.
    pub result_type: GraphqlSemanticTypeRef,
    /// Optional root-level result disclosure contract.
    ///
    /// Custom scalar and enum results always carry this field. Object results
    /// may carry it only to tighten their selected-field disclosure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_disclosure: Option<GraphqlSemanticResultDisclosure>,
    /// Whether this exact operation is composed into the finished root.
    pub is_exposed: bool,
    /// Whether an authoritative fixed or dynamic authorization policy exists.
    pub has_authorization_policy: bool,
    /// Closed AI execution classification. Present only for mutation roots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_mutation_execution: Option<AiMutationExecutionPolicy>,
    /// Subscription observation semantics. Absent for queries and mutations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_observation: Option<GraphqlSubscriptionObservationDescriptor>,
    /// Stable semantic fingerprint for this operation.
    pub fingerprint: String,
}

/// Metadata trait implemented beside a handwritten resolver root.
pub trait GraphqlCustomOperationMetadata {
    /// Returns canonical semantic declarations authored beside the resolver.
    fn graphql_custom_operations() -> &'static [GraphqlSemanticOperationDescriptor];

    /// Returns direct handwritten result-object semantics authored beside the
    /// resolver declarations.
    ///
    /// Macro-generated implementations provide this automatically. The empty
    /// default preserves compatibility for manually implemented metadata.
    fn graphql_custom_result_types() -> &'static [GraphqlEntitySemanticMetadata] {
        &[]
    }

    /// Returns result declarations with the local Rust type identity when known.
    #[doc(hidden)]
    fn graphql_custom_result_type_sources() -> Vec<GraphqlSemanticEntitySource> {
        Self::graphql_custom_result_types()
            .iter()
            .map(|metadata| GraphqlSemanticEntitySource {
                metadata,
                type_id: None,
                source_name: std::any::type_name::<Self>(),
            })
            .collect()
    }
}

/// Local declaration provenance for semantic catalogue composition by `schema_roots!`.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct GraphqlSemanticEntitySource {
    metadata: &'static GraphqlEntitySemanticMetadata,
    type_id: Option<TypeId>,
    source_name: &'static str,
}

impl GraphqlSemanticEntitySource {
    /// Captures the Rust type that declared this metadata.
    pub fn of<T: 'static>(metadata: &'static GraphqlEntitySemanticMetadata) -> Self {
        Self {
            metadata,
            type_id: Some(TypeId::of::<T>()),
            source_name: std::any::type_name::<T>(),
        }
    }

    /// Returns the original declaration before schema-level bindings.
    pub const fn metadata(&self) -> &'static GraphqlEntitySemanticMetadata {
        self.metadata
    }

    /// Returns the Rust type name when this declaration captured a concrete type.
    pub fn rust_type_name(&self) -> Option<&'static str> {
        self.type_id.map(|_| self.source_name)
    }
}

/// Metadata trait implemented by a described handwritten GraphQL object.
pub trait GraphqlSemanticObjectMetadata {
    /// Returns the canonical public object-field semantic declaration.
    fn graphql_semantic_object() -> &'static GraphqlEntitySemanticMetadata;
}

/// Common metadata boundary for a GraphQL entity or handwritten result type.
///
/// Proc-macro generated custom roots use this trait to collect the direct
/// result object without a second `schema_roots!` semantic-type list.
pub trait GraphqlSemanticResultTypeMetadata {
    /// Returns the canonical public result-object semantic declaration.
    fn graphql_semantic_result_type() -> &'static GraphqlEntitySemanticMetadata;
}

/// Versioned canonical semantic graph for one composed GraphQL schema.
///
/// The entire graph is a trusted host assertion. Public fields and Deserialize
/// allow hosts to supply descriptors without using their constructors. Generated
/// reach follows operations, relationship arguments and entity metadata; a
/// custom resolver reusing a generated input receives that entity's disclosure.
/// Consumers cannot prove resolver interpretation from these assertions.
/// Host-only generated input member contracts are not serialized; reattach
/// producer metadata after a public JSON/extension round trip for AI compilation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GraphqlSemanticCatalog {
    /// Wire version.
    pub version: u16,
    /// Public entities ordered by GraphQL name.
    pub entities: Vec<GraphqlEntitySemanticMetadata>,
    /// Public operations ordered by root coordinate.
    pub operations: Vec<GraphqlSemanticOperationDescriptor>,
    /// How the serving host matches declared scope requirements.
    ///
    /// Absent from the wire, and from the fingerprint, when exact; a document
    /// without the field is exact. `host_custom` tells every consumer that
    /// exact string matching of the schema's scope requirements does not
    /// apply: only the serving host decides them. A consumer that cannot
    /// honour that must refuse the catalogue rather than compare scopes.
    #[serde(default, skip_serializing_if = "GraphqlScopeMatchingMode::is_exact")]
    pub scope_matching: GraphqlScopeMatchingMode,
    /// Stable fingerprint over the public versioned semantic graph.
    /// Host-only generated input member contracts are excluded.
    pub fingerprint: String,
}

impl GraphqlSemanticCatalog {
    /// Composes generated entity and operation semantics.
    ///
    /// Publicly equal copies of one entity become one entity that keeps the
    /// [`generated_input_members`](GraphqlEntitySemanticMetadata::generated_input_members)
    /// of every copy, whatever their order.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid, duplicate, unsafe, or excessive metadata,
    /// and for equal copies whose host-only input members conflict.
    pub fn compose(
        entities: impl IntoIterator<Item = GraphqlEntitySemanticMetadata>,
        operation_catalog: &GraphqlOperationCatalog,
    ) -> Result<Self, GraphqlSemanticError> {
        let entities = normalize_composed_entities(entities)?;
        let operations = operation_catalog
            .operations()
            .iter()
            .filter(|operation| operation.is_exposed())
            .map(GraphqlSemanticOperationDescriptor::from_generated)
            .collect::<Result<Vec<_>, _>>()?;
        Self::new(entities, operations, operation_catalog.scope_matching())
    }

    /// Composes generated semantics with explicitly declared custom roots.
    /// Equal entity copies are merged as in [`Self::compose`].
    ///
    /// # Errors
    ///
    /// Returns an error for duplicate coordinates, any invalid metadata, or
    /// equal copies whose host-only input members conflict.
    pub fn compose_with_custom(
        entities: impl IntoIterator<Item = GraphqlEntitySemanticMetadata>,
        operation_catalog: &GraphqlOperationCatalog,
        custom: impl IntoIterator<Item = GraphqlSemanticOperationDescriptor>,
    ) -> Result<Self, GraphqlSemanticError> {
        let entities = normalize_composed_entities(entities)?;
        let mut operations = operation_catalog
            .operations()
            .iter()
            .filter(|operation| operation.is_exposed())
            .map(GraphqlSemanticOperationDescriptor::from_generated)
            .collect::<Result<Vec<_>, _>>()?;
        operations.extend(custom);
        Self::new(entities, operations, operation_catalog.scope_matching())
    }

    /// Composes a static schema catalogue using each declaration's Rust provenance.
    /// Registered generated entities take their metadata from `bind_generated`.
    ///
    /// # Errors
    /// Returns an error for conflicting entity declarations or invalid catalogue metadata.
    #[doc(hidden)]
    pub fn compose_with_custom_sources(
        generated: impl IntoIterator<Item = GraphqlSemanticEntitySource>,
        custom_types: impl IntoIterator<Item = GraphqlSemanticEntitySource>,
        operation_catalog: &GraphqlOperationCatalog,
        custom_operations: impl IntoIterator<Item = GraphqlSemanticOperationDescriptor>,
        mut bind_generated: impl FnMut(GraphqlEntitySemanticMetadata) -> GraphqlEntitySemanticMetadata,
    ) -> Result<Self, GraphqlSemanticError> {
        let mut sources = BTreeMap::<
            _,
            (
                GraphqlSemanticEntitySource,
                bool,
                Cow<'static, GraphqlEntitySemanticMetadata>,
            ),
        >::new();
        for (source, generated) in generated
            .into_iter()
            .map(|source| (source, true))
            .chain(custom_types.into_iter().map(|source| (source, false)))
        {
            let entity_name = source.metadata.entity_name.as_str();
            match sources.entry(entity_name) {
                Entry::Vacant(entry) => {
                    entry.insert((source, generated, Cow::Borrowed(source.metadata)));
                }
                Entry::Occupied(mut entry) => {
                    let (first, first_generated, merged) = entry.get_mut();
                    let first_name = first.source_name;
                    let conflict = |message| {
                        GraphqlSemanticError::entity_conflict(
                            message,
                            format!(
                                "{entity_name:?} from {first_name:?} and {:?}",
                                source.source_name
                            ),
                        )
                    };
                    let compatible_identity = match (first.type_id, source.type_id) {
                        (Some(first), Some(second)) => first == second,
                        // Preserve exact deduplication for legacy manual custom metadata.
                        _ => !*first_generated,
                    };
                    if !compatible_identity {
                        return Err(conflict(ENTITY_CONFLICT));
                    }
                    // The same declaration listed again has nothing to merge.
                    if !std::ptr::eq(first.metadata, source.metadata) {
                        let copies = normalize_composed_entities([
                            merged.as_ref().clone(),
                            source.metadata.clone(),
                        ])
                        .map_err(|error| conflict(error.message()))?;
                        let Ok([entity]) = <[_; 1]>::try_from(copies) else {
                            return Err(conflict(ENTITY_CONFLICT));
                        };
                        *merged = Cow::Owned(entity);
                    }
                    // A legacy declaration must not obscure typed provenance
                    // from another declaration of the same GraphQL name.
                    if first.type_id.is_none() && source.type_id.is_some() {
                        *first = source;
                        *first_generated = generated;
                    }
                }
            }
        }
        let entities = sources.into_values().map(|(_, generated, metadata)| {
            let metadata = metadata.into_owned();
            if generated {
                bind_generated(metadata)
            } else {
                metadata
            }
        });
        Self::compose_with_custom(entities, operation_catalog, custom_operations)
    }

    /// Composes explicitly constructed entity and operation descriptors, for
    /// schemas that are not described by a static operation catalogue, such as
    /// runtime-composed GraphQL schemas.
    /// Equal entity copies are merged as in [`Self::compose`].
    ///
    /// # Errors
    ///
    /// Returns an error for duplicate coordinates, any invalid metadata, or
    /// equal copies whose host-only input members conflict.
    pub fn compose_descriptors(
        entities: impl IntoIterator<Item = GraphqlEntitySemanticMetadata>,
        operations: impl IntoIterator<Item = GraphqlSemanticOperationDescriptor>,
    ) -> Result<Self, GraphqlSemanticError> {
        Self::new(
            normalize_composed_entities(entities)?,
            operations.into_iter().collect(),
            GraphqlScopeMatchingMode::Exact,
        )
    }

    /// Returns this catalogue with its scope requirements declared as matched
    /// by `scope_matching`, and a recomputed fingerprint.
    ///
    /// [`Self::compose`] takes the mode from its operation catalogue
    /// ([`GraphqlOperationCatalog::with_scope_matching`]); use this for a
    /// catalogue composed another way, such as from runtime descriptors.
    ///
    /// # Errors
    ///
    /// Returns an error when the catalogue fails validation.
    pub fn with_scope_matching(
        mut self,
        scope_matching: GraphqlScopeMatchingMode,
    ) -> Result<Self, GraphqlSemanticError> {
        self.scope_matching = scope_matching;
        self.fingerprint = self.compute_fingerprint()?;
        self.validate()?;
        Ok(self)
    }

    fn new(
        entities: Vec<GraphqlEntitySemanticMetadata>,
        mut operations: Vec<GraphqlSemanticOperationDescriptor>,
        scope_matching: GraphqlScopeMatchingMode,
    ) -> Result<Self, GraphqlSemanticError> {
        let exportable_results = exportable_entity_results(&entities);
        for operation in &mut operations {
            // Inheritance must never repair a stale or malformed caller descriptor.
            validate_operation(operation)?;
            if operation.source != GraphqlSemanticOperationSource::Generated {
                continue;
            }
            let entity = entities
                .iter()
                .find(|entity| {
                    Some(&entity.entity_name) == operation.generated_entity_name.as_ref()
                })
                .ok_or_else(|| {
                    GraphqlSemanticError::new("generated semantic operation entity is absent")
                })?;
            let inherited_export = if exportable_results.contains(&entity.entity_name) {
                GraphqlSemanticExport::Exportable
            } else {
                GraphqlSemanticExport::NeverExport
            };
            let mut disclosure =
                operation
                    .result_disclosure
                    .unwrap_or(GraphqlSemanticResultDisclosure::new(
                        entity.default_classification,
                        inherited_export,
                    ));
            disclosure.classification =
                disclosure.classification.max(entity.default_classification);
            if inherited_export == GraphqlSemanticExport::NeverExport {
                disclosure.export = GraphqlSemanticExport::NeverExport;
            }
            operation.result_disclosure = Some(disclosure);
            operation.fingerprint = operation.compute_fingerprint()?;
        }
        operations.sort_by(|left, right| {
            (left.kind, left.field_name.as_str()).cmp(&(right.kind, right.field_name.as_str()))
        });
        let mut catalog = Self {
            version: GRAPHQL_SEMANTIC_CATALOG_VERSION,
            entities,
            operations,
            scope_matching,
            fingerprint: String::new(),
        };
        catalog.fingerprint = catalog.compute_fingerprint()?;
        catalog.validate()?;
        Ok(catalog)
    }

    /// Validates the complete semantic graph and its fingerprint.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported versions, malformed public metadata,
    /// duplicate identities, bounds violations, or a stale fingerprint.
    pub fn validate(&self) -> Result<(), GraphqlSemanticError> {
        if self.version != GRAPHQL_SEMANTIC_CATALOG_VERSION {
            return Err(GraphqlSemanticError::new(
                "semantic catalogue version is unsupported",
            ));
        }
        if self.entities.len() > MAXIMUM_ENTITIES || self.operations.len() > MAXIMUM_OPERATIONS {
            return Err(GraphqlSemanticError::new("semantic catalogue is too large"));
        }
        if self
            .entities
            .windows(2)
            .any(|pair| pair[0].entity_name >= pair[1].entity_name)
        {
            return Err(GraphqlSemanticError::new(
                "semantic entity ordering is not canonical",
            ));
        }
        if self.operations.windows(2).any(|pair| {
            (pair[0].kind, pair[0].field_name.as_str())
                >= (pair[1].kind, pair[1].field_name.as_str())
        }) {
            return Err(GraphqlSemanticError::new(
                "semantic operation ordering is not canonical",
            ));
        }
        let mut entity_names = BTreeSet::new();
        for entity in &self.entities {
            validate_entity(entity)?;
            if !entity_names.insert(&entity.entity_name) {
                return Err(GraphqlSemanticError::new("semantic entity is duplicated"));
            }
        }
        let mut coordinates = BTreeSet::new();
        for operation in &self.operations {
            validate_operation(operation)?;
            if let Some(entity_name) = &operation.generated_entity_name
                && !entity_names.contains(entity_name)
            {
                return Err(GraphqlSemanticError::new(
                    "generated semantic operation entity is absent",
                ));
            }
            if !coordinates.insert((operation.kind, &operation.field_name)) {
                return Err(GraphqlSemanticError::new(
                    "semantic operation is duplicated",
                ));
            }
        }
        if !valid_fingerprint(&self.fingerprint) || self.compute_fingerprint()? != self.fingerprint
        {
            return Err(GraphqlSemanticError::new(
                "semantic catalogue fingerprint is stale",
            ));
        }
        Ok(())
    }

    /// Encodes a strict canonical extension payload.
    ///
    /// Small catalogues whose inline JSON fits within 1 MiB retain the legacy
    /// inline wire layout so existing consumers decode them unchanged. Larger
    /// catalogues automatically switch to the deduplicated compact wire layout
    /// (`encoding: "compact-v1"`), which [`Self::from_extension_payload`]
    /// decodes back to the exact same [`GraphqlSemanticCatalog`] and
    /// fingerprint.
    ///
    /// # Errors
    ///
    /// Returns an error when validation or serialization fails.
    pub fn extension_payload(&self) -> Result<serde_json::Value, GraphqlSemanticError> {
        self.validate()?;
        if compact::inline_fits_threshold(self, compact::INLINE_EXTENSION_PAYLOAD_THRESHOLD_BYTES)?
        {
            serde_json::to_value(self)
                .map_err(|_| GraphqlSemanticError::new("semantic catalogue encoding failed"))
        } else {
            compact::encode(self)
        }
    }

    /// Encodes this catalogue unconditionally in the deduplicated compact wire
    /// layout (`encoding: "compact-v1"`).
    ///
    /// [`Self::from_extension_payload`] accepts both this compact layout and
    /// the legacy inline layout and restores the identical
    /// [`GraphqlSemanticCatalog`] and fingerprint.
    ///
    /// # Errors
    ///
    /// Returns an error when validation or serialization fails.
    pub fn compact_extension_payload(&self) -> Result<serde_json::Value, GraphqlSemanticError> {
        self.validate()?;
        compact::encode(self)
    }

    /// Decodes and validates a semantic extension payload in either the legacy
    /// inline layout or the deduplicated compact layout (`compact-v1`).
    ///
    /// # Errors
    ///
    /// Returns an error for malformed, unsupported, or stale payloads.
    pub fn from_extension_payload(
        payload: serde_json::Value,
    ) -> Result<Self, GraphqlSemanticError> {
        let catalog: Self = if payload
            .as_object()
            .is_some_and(|map| map.contains_key("encoding"))
        {
            compact::decode(payload)?
        } else {
            serde_json::from_value(payload)
                .map_err(|_| GraphqlSemanticError::new("semantic catalogue payload is invalid"))?
        };
        catalog.validate()?;
        Ok(catalog)
    }

    /// Creates the generic router-protocol extension carrier using the default
    /// 1 MiB descriptor extension payload limit.
    ///
    /// # Errors
    ///
    /// Returns an error when semantic or protocol validation fails.
    #[cfg(feature = "router-protocol")]
    pub fn router_protocol_extension(
        &self,
    ) -> Result<graphql_orm_router_protocol::DescriptorExtension, GraphqlSemanticError> {
        graphql_orm_router_protocol::DescriptorExtension::new(
            GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME,
            GRAPHQL_SEMANTIC_CATALOG_VERSION,
            self.extension_payload()?,
        )
        .map_err(|_| GraphqlSemanticError::new("semantic catalogue extension is invalid"))
    }

    /// Creates the generic router-protocol extension carrier using the
    /// deduplicated compact wire layout and the default 1 MiB limit.
    ///
    /// # Errors
    ///
    /// Returns an error when semantic or protocol validation fails.
    #[cfg(feature = "router-protocol")]
    pub fn compact_router_protocol_extension(
        &self,
    ) -> Result<graphql_orm_router_protocol::DescriptorExtension, GraphqlSemanticError> {
        graphql_orm_router_protocol::DescriptorExtension::new(
            GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME,
            GRAPHQL_SEMANTIC_CATALOG_VERSION,
            self.compact_extension_payload()?,
        )
        .map_err(|_| GraphqlSemanticError::new("semantic catalogue extension is invalid"))
    }

    /// Creates the generic router-protocol extension carrier with an explicit
    /// bounded extension payload byte cap up to
    /// [`graphql_orm_router_protocol::MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES`].
    ///
    /// Small catalogues whose inline JSON fits within the smaller of 1 MiB and
    /// `max_payload_bytes` retain the legacy inline v3 wire layout. Larger
    /// catalogues attempt `compact-v1`; if compact format bounds cannot be met
    /// (for example, more unique interned type references than the compact
    /// table ceiling), this falls back to the inline v3 wire layout when it
    /// fits within `max_payload_bytes`, and otherwise returns the compact
    /// encoding limit error.
    ///
    /// # Errors
    ///
    /// Returns an error when semantic, compact-limit, or protocol validation
    /// fails.
    #[cfg(feature = "router-protocol")]
    pub fn router_protocol_extension_with_max_payload_bytes(
        &self,
        max_payload_bytes: usize,
    ) -> Result<graphql_orm_router_protocol::DescriptorExtension, GraphqlSemanticError> {
        if max_payload_bytes == 0
            || max_payload_bytes
                > graphql_orm_router_protocol::MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES
        {
            return Err(GraphqlSemanticError::new(
                "semantic catalogue extension is invalid",
            ));
        }
        self.validate()?;
        let inline_threshold =
            compact::INLINE_EXTENSION_PAYLOAD_THRESHOLD_BYTES.min(max_payload_bytes);
        let payload = if compact::inline_fits_threshold(self, inline_threshold)? {
            serde_json::to_value(self)
                .map_err(|_| GraphqlSemanticError::new("semantic catalogue encoding failed"))?
        } else {
            match compact::encode(self) {
                Ok(compact_payload) => compact_payload,
                Err(compact_error) => {
                    if max_payload_bytes > inline_threshold
                        && compact::inline_fits_threshold(self, max_payload_bytes)?
                    {
                        serde_json::to_value(self).map_err(|_| {
                            GraphqlSemanticError::new("semantic catalogue encoding failed")
                        })?
                    } else {
                        return Err(compact_error);
                    }
                }
            }
        };
        graphql_orm_router_protocol::DescriptorExtension::new_with_max_payload_bytes(
            GRAPHQL_SEMANTIC_CATALOG_EXTENSION_NAME,
            GRAPHQL_SEMANTIC_CATALOG_VERSION,
            payload,
            max_payload_bytes,
        )
        .map_err(|_| GraphqlSemanticError::new("semantic catalogue extension is invalid"))
    }

    fn compute_fingerprint(&self) -> Result<String, GraphqlSemanticError> {
        use std::io::Write as _;

        #[derive(Serialize)]
        struct OperationFingerprintInput<'a> {
            kind: GraphqlOperationKind,
            field_name: &'a str,
            source: GraphqlSemanticOperationSource,
            generated_category: Option<GeneratedGraphqlOperationCategory>,
            generated_entity_name: &'a Option<String>,
            description: &'a str,
            arguments: &'a [GraphqlSemanticArgumentDescriptor],
            result_type: &'a GraphqlSemanticTypeRef,
            result_disclosure: &'a Option<GraphqlSemanticResultDisclosure>,
            is_exposed: bool,
            has_authorization_policy: bool,
            ai_mutation_execution: Option<AiMutationExecutionPolicy>,
            subscription_observation: &'a Option<GraphqlSubscriptionObservationDescriptor>,
        }

        // Stream canonical JSON directly into SHA-256 one entity and one
        // operation at a time so fingerprinting never materializes a second
        // full catalogue JSON tree or byte buffer. Top-level keys are in
        // UTF-8 canonical order: algorithm, entities, operations, version.
        let mut writer = crate::canonical::Sha256Writer::new();
        writer
            .write_all(br#"{"algorithm":"#)
            .expect("hasher write succeeds");
        serde_json::to_writer(&mut writer, GRAPHQL_SEMANTIC_FINGERPRINT_ALGORITHM)
            .expect("algorithm serializes");
        writer
            .write_all(br#","entities":["#)
            .expect("hasher write succeeds");
        for (index, entity) in self.entities.iter().enumerate() {
            if index > 0 {
                writer.write_all(b",").expect("hasher write succeeds");
            }
            let value = fingerprint_value(entity)?;
            crate::canonical::write_canonical_json(&value, &mut writer)
                .expect("canonical semantic entity writes");
        }
        writer
            .write_all(br#"],"operations":["#)
            .expect("hasher write succeeds");
        for (index, operation) in self.operations.iter().enumerate() {
            if index > 0 {
                writer.write_all(b",").expect("hasher write succeeds");
            }
            let input = OperationFingerprintInput {
                kind: operation.kind,
                field_name: &operation.field_name,
                source: operation.source,
                generated_category: operation.generated_category,
                generated_entity_name: &operation.generated_entity_name,
                description: &operation.description,
                arguments: &operation.arguments,
                result_type: &operation.result_type,
                result_disclosure: &operation.result_disclosure,
                is_exposed: operation.is_exposed,
                has_authorization_policy: operation.has_authorization_policy,
                ai_mutation_execution: operation.ai_mutation_execution,
                subscription_observation: &operation.subscription_observation,
            };
            let value = fingerprint_value(input)?;
            crate::canonical::write_canonical_json(&value, &mut writer)
                .expect("canonical semantic operation writes");
        }
        writer.write_all(b"]").expect("hasher write succeeds");
        // Exact matching is omitted so existing fingerprints are unchanged.
        // Canonical key order places it between operations and version.
        if !self.scope_matching.is_exact() {
            writer
                .write_all(br#","scope_matching":"#)
                .expect("hasher write succeeds");
            serde_json::to_writer(&mut writer, &self.scope_matching)
                .expect("scope matching serializes");
        }
        writer
            .write_all(br#","version":"#)
            .expect("hasher write succeeds");
        serde_json::to_writer(&mut writer, &self.version).expect("version serializes");
        writer.write_all(b"}").expect("hasher write succeeds");
        Ok(writer.finish_hex())
    }
}

impl GraphqlSemanticOperationDescriptor {
    fn from_generated(
        operation: &crate::GraphqlResolverOperationDescriptor,
    ) -> Result<Self, GraphqlSemanticError> {
        let generated = operation.generated();
        let arguments = generated
            .arguments()
            .iter()
            .map(|argument| {
                Ok(GraphqlSemanticArgumentDescriptor {
                    graphql_name: argument.graphql_name().to_owned(),
                    description: argument.description().to_owned(),
                    type_ref: parse_graphql_type(argument.graphql_type())?,
                })
            })
            .collect::<Result<Vec<_>, GraphqlSemanticError>>()?;
        let mut descriptor = Self {
            kind: operation.kind(),
            field_name: operation.field_name().to_owned(),
            source: GraphqlSemanticOperationSource::Generated,
            generated_category: Some(operation.category()),
            generated_entity_name: Some(operation.entity_name().to_owned()),
            description: operation.description().to_owned(),
            arguments,
            result_type: parse_graphql_type(operation.graphql_result_type())?,
            result_disclosure: None,
            is_exposed: operation.is_exposed(),
            has_authorization_policy: !matches!(
                operation.authorization(),
                crate::GraphqlAuthorizationRequirement::Public
            ),
            ai_mutation_execution: (operation.kind() == GraphqlOperationKind::Mutation)
                .then_some(operation.ai_mutation_execution()),
            subscription_observation: (operation.kind() == GraphqlOperationKind::Subscription)
                .then_some(GraphqlSubscriptionObservationDescriptor {
                    replay_mode: GraphqlSubscriptionReplayMode::BestEffort,
                    maximum_duration_seconds: None,
                    maximum_events: None,
                    condition_fields: Vec::new(),
                }),
            fingerprint: String::new(),
        };
        descriptor.fingerprint = descriptor.compute_fingerprint()?;
        Ok(descriptor)
    }

    /// Constructs a validated ORM-generated operation declaration for a root
    /// that has no static resolver descriptor, such as a runtime-composed
    /// collection root.
    ///
    /// Mutations start as [`AiMutationExecutionPolicy::Prohibited`]; use
    /// [`Self::with_ai_mutation_execution`] to classify them.
    ///
    /// The generated label is an assertion by trusted host code that the
    /// resolver is the ORM's generated resolver. Consumers check canonical
    /// input identities and shapes to limit what this label can disclose.
    /// Those checks cannot prove how a host resolver interprets canonical
    /// arguments. Generated reach also follows relationship argument descriptors
    /// and entity metadata. Catalogue structs have public fields and implement
    /// Deserialize: the entire catalogue is a trusted host assertion, not proof
    /// of resolver behavior. A custom root reusing a real generated input gets
    /// that entity's generated disclosure even if its resolver interprets the
    /// members differently. Other input types require handwritten disclosure.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid names, descriptions, arguments, or types.
    #[allow(clippy::too_many_arguments)]
    pub fn generated(
        kind: GraphqlOperationKind,
        category: GeneratedGraphqlOperationCategory,
        entity_name: impl Into<String>,
        field_name: impl Into<String>,
        description: impl Into<String>,
        arguments: Vec<GraphqlSemanticArgumentDescriptor>,
        result_type: GraphqlSemanticTypeRef,
        has_authorization_policy: bool,
    ) -> Result<Self, GraphqlSemanticError> {
        let mut descriptor = Self {
            kind,
            field_name: field_name.into(),
            source: GraphqlSemanticOperationSource::Generated,
            generated_category: Some(category),
            generated_entity_name: Some(entity_name.into()),
            description: description.into(),
            arguments,
            result_type,
            result_disclosure: None,
            is_exposed: true,
            has_authorization_policy,
            ai_mutation_execution: (kind == GraphqlOperationKind::Mutation)
                .then_some(AiMutationExecutionPolicy::Prohibited),
            subscription_observation: None,
            fingerprint: String::new(),
        };
        validate_operation_structure(&descriptor)?;
        descriptor.fingerprint = descriptor.compute_fingerprint()?;
        Ok(descriptor)
    }

    /// Constructs a validated custom operation declaration.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid names, descriptions, arguments, or types.
    #[allow(clippy::too_many_arguments)]
    pub fn custom(
        kind: GraphqlOperationKind,
        field_name: impl Into<String>,
        description: impl Into<String>,
        arguments: Vec<GraphqlSemanticArgumentDescriptor>,
        result_type: GraphqlSemanticTypeRef,
        has_authorization_policy: bool,
    ) -> Result<Self, GraphqlSemanticError> {
        let result_disclosure = result_type
            .leaf_kind()
            .is_some_and(|kind| {
                matches!(
                    kind,
                    GraphqlSemanticTypeKind::Scalar | GraphqlSemanticTypeKind::Enum
                )
            })
            .then_some(GraphqlSemanticResultDisclosure::fail_safe());
        let mut descriptor = Self {
            kind,
            field_name: field_name.into(),
            source: GraphqlSemanticOperationSource::Custom,
            generated_category: None,
            generated_entity_name: None,
            description: description.into(),
            arguments,
            result_type,
            result_disclosure,
            is_exposed: true,
            has_authorization_policy,
            ai_mutation_execution: (kind == GraphqlOperationKind::Mutation)
                .then_some(AiMutationExecutionPolicy::Prohibited),
            subscription_observation: None,
            fingerprint: String::new(),
        };
        validate_operation_structure(&descriptor)?;
        descriptor.fingerprint = descriptor.compute_fingerprint()?;
        Ok(descriptor)
    }

    /// Attaches an explicit root result disclosure contract.
    ///
    /// The contract may tighten object-field disclosure but never weakens it.
    /// A secret result cannot be marked exportable, and a list ceiling is
    /// accepted only for a scalar or enum list result.
    ///
    /// # Errors
    ///
    /// Returns an error when the result contract is malformed or incompatible
    /// with the declared GraphQL result shape.
    pub fn with_result_disclosure(
        mut self,
        disclosure: GraphqlSemanticResultDisclosure,
    ) -> Result<Self, GraphqlSemanticError> {
        self.result_disclosure = Some(disclosure);
        self.fingerprint.clear();
        validate_operation_structure(&self)?;
        self.fingerprint = self.compute_fingerprint()?;
        Ok(self)
    }

    /// Overrides the semantic leaf kind for a custom scalar or enum wrapper.
    ///
    /// This does not change the public GraphQL type name or SDL signature. It
    /// exists for custom scalar/enum Rust types that cannot be identified from
    /// their GraphQL name alone by the metadata macro.
    ///
    /// # Errors
    ///
    /// Returns an error for generated operations or an object override.
    pub fn with_custom_result_leaf_kind(
        mut self,
        kind: GraphqlSemanticTypeKind,
    ) -> Result<Self, GraphqlSemanticError> {
        if self.source != GraphqlSemanticOperationSource::Custom
            || kind == GraphqlSemanticTypeKind::Object
        {
            return Err(GraphqlSemanticError::new(
                "custom result kind override is invalid",
            ));
        }
        self.result_type.set_leaf_kind(kind);
        if self.result_disclosure.is_none() {
            self.result_disclosure = Some(GraphqlSemanticResultDisclosure::fail_safe());
        }
        self.fingerprint.clear();
        validate_operation_structure(&self)?;
        self.fingerprint = self.compute_fingerprint()?;
        Ok(self)
    }

    /// Classifies one custom mutation for AI execution.
    ///
    /// This declaration does not register the operation, authorize a user,
    /// satisfy resolver policy, or grant approval. An omitted classification
    /// remains [`AiMutationExecutionPolicy::Prohibited`].
    ///
    /// # Errors
    ///
    /// Returns an error when attached to a query or subscription.
    pub fn with_ai_mutation_execution(
        mut self,
        policy: AiMutationExecutionPolicy,
    ) -> Result<Self, GraphqlSemanticError> {
        if self.kind != GraphqlOperationKind::Mutation {
            return Err(GraphqlSemanticError::new(
                "AI mutation execution policy is invalid for this operation",
            ));
        }
        self.ai_mutation_execution = Some(policy);
        self.fingerprint.clear();
        validate_operation_structure(&self)?;
        self.fingerprint = self.compute_fingerprint()?;
        Ok(self)
    }

    /// Attaches bounded observation semantics to a custom subscription.
    ///
    /// This declaration remains descriptive. A durable waiter must separately
    /// bind an authoritative runtime replay source for the exact operation.
    ///
    /// # Errors
    ///
    /// Returns an error when used on a non-subscription operation or when the
    /// observation contract is malformed or unbounded.
    pub fn with_subscription_observation(
        mut self,
        observation: GraphqlSubscriptionObservationDescriptor,
    ) -> Result<Self, GraphqlSemanticError> {
        self.subscription_observation = Some(observation);
        self.fingerprint.clear();
        validate_operation_structure(&self)?;
        self.fingerprint = self.compute_fingerprint()?;
        Ok(self)
    }

    fn compute_fingerprint(&self) -> Result<String, GraphqlSemanticError> {
        let mut value = fingerprint_value(self)?;
        value
            .as_object_mut()
            .expect("semantic operation is object")
            .remove("fingerprint");
        Ok(crate::canonical::canonical_json_hash(&value))
    }
}

// An over-deep type reference is the only part of a fingerprint input that
// refuses to serialize. Some inputs are fingerprinted before they are validated.
fn fingerprint_value(input: impl Serialize) -> Result<serde_json::Value, GraphqlSemanticError> {
    serde_json::to_value(input).map_err(|_| GraphqlSemanticError::new(type_ref::NESTING_INVALID))
}

fn validate_entity(entity: &GraphqlEntitySemanticMetadata) -> Result<(), GraphqlSemanticError> {
    if !valid_graphql_name(&entity.entity_name) {
        return Err(GraphqlSemanticError::new("semantic entity name is invalid"));
    }
    validate_semantic_description(&entity.description)?;
    if entity.fields.len() > MAXIMUM_FIELDS_PER_ENTITY {
        return Err(GraphqlSemanticError::new(
            "semantic entity has too many fields",
        ));
    }
    let mut hidden_coordinates = BTreeSet::new();
    for member in &entity.generated_input_members {
        let entity_name = &entity.entity_name;
        let canonical = match member.kind {
            GraphqlGeneratedInputKind::Create => {
                member.input_type == format!("Create{entity_name}Input")
            }
            GraphqlGeneratedInputKind::Update => {
                member.input_type == format!("Update{entity_name}Input")
            }
            GraphqlGeneratedInputKind::Where => {
                member.input_type == format!("{entity_name}WhereInput")
            }
            GraphqlGeneratedInputKind::OrderBy => {
                member.input_type == format!("{entity_name}OrderByInput")
            }
            GraphqlGeneratedInputKind::KeysetOrderBy => {
                member.input_type == format!("{entity_name}KeysetOrderByInput")
            }
            GraphqlGeneratedInputKind::Key => member.input_type == format!("{entity_name}KeyInput"),
            GraphqlGeneratedInputKind::Links => {
                member.input_type == format!("{entity_name}LinksInput")
            }
            GraphqlGeneratedInputKind::LinkChange => member
                .input_type
                .strip_prefix(entity_name)
                .and_then(|name| name.strip_suffix("LinkChangeInput"))
                .is_some_and(|relation| !relation.is_empty()),
        };
        if !canonical {
            return Err(GraphqlSemanticError::new(
                "generated undisclosed input identity is invalid",
            ));
        }
        let nullable = match &member.type_ref {
            GraphqlSemanticTypeRef::Named { nullable, .. }
            | GraphqlSemanticTypeRef::List { nullable, .. } => *nullable,
        };
        if !valid_graphql_name(&member.input_type)
            || !valid_graphql_name(&member.field_name)
            || member.required == nullable
            || !hidden_coordinates.insert((&member.input_type, &member.field_name))
        {
            return Err(GraphqlSemanticError::new(
                "generated undisclosed input member contract is invalid",
            ));
        }
        member.type_ref.validate(0)?;
        if let Some(input) = &member.filter_input {
            if member.kind != GraphqlGeneratedInputKind::Where || input.type_ref != member.type_ref
            {
                return Err(GraphqlSemanticError::new(
                    "generated undisclosed filter contract does not match its member",
                ));
            }
            input.validate()?;
        }
    }
    let mut fields = BTreeSet::new();
    for field in &entity.fields {
        if !valid_graphql_name(&field.field_name) || !fields.insert(&field.field_name) {
            return Err(GraphqlSemanticError::new(
                "semantic field identity is invalid",
            ));
        }
        validate_semantic_description(&field.description)?;
        field.type_ref.validate(0)?;
        if field.classification < entity.default_classification {
            return Err(GraphqlSemanticError::new(
                "semantic field weakens entity classification",
            ));
        }
        if field.classification == GraphqlSemanticClassification::Secret
            && field.export != GraphqlSemanticExport::NeverExport
        {
            return Err(GraphqlSemanticError::new(
                "secret semantic field is exportable",
            ));
        }
        validate_sorted_unique(&field.filter_operators)?;
        match &field.filter_input {
            None if field.filter_operators.is_empty() => {}
            Some(input) if !field.filter_operators.is_empty() && field.relationship.is_none() => {
                input.validate()?;
                let meanings = input
                    .operators
                    .iter()
                    .map(|op| op.operator)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                if meanings != field.filter_operators {
                    return Err(GraphqlSemanticError::new(
                        "semantic filter meanings differ from field capabilities",
                    ));
                }
            }
            _ => {
                return Err(GraphqlSemanticError::new(
                    "semantic filter input contract is missing or unexpected",
                ));
            }
        }

        validate_sorted_unique(&field.aggregate_operators)?;
        if field
            .aggregate_operators
            .contains(&GraphqlAggregateOperator::Sum)
            && !matches!(
                field.aggregate_value_kind,
                Some(
                    GraphqlAggregateValueKind::Integral
                        | GraphqlAggregateValueKind::Decimal
                        | GraphqlAggregateValueKind::Floating
                )
            )
        {
            return Err(GraphqlSemanticError::new(
                "semantic sum result kind is invalid",
            ));
        }
        if let Some(relationship) = &field.relationship {
            if !valid_graphql_name(&relationship.target)
                || relationship.arguments.len() > MAXIMUM_ARGUMENTS
            {
                return Err(GraphqlSemanticError::new(
                    "semantic relationship is invalid",
                ));
            }
            validate_arguments(&relationship.arguments)?;
            validate_collection_bound(field, relationship)?;
        }
    }
    if entity.label_fields.len() > GRAPHQL_SEMANTIC_MAXIMUM_LABEL_FIELDS {
        return Err(GraphqlSemanticError::new(
            "semantic entity has too many label fields",
        ));
    }
    let mut labels = BTreeSet::new();
    for label in &entity.label_fields {
        let eligible = entity.fields.iter().any(|field| {
            &field.field_name == label
                && field.selectable
                && field.relationship.is_none()
                && matches!(
                    field.type_ref,
                    GraphqlSemanticTypeRef::Named {
                        kind: GraphqlSemanticTypeKind::Scalar | GraphqlSemanticTypeKind::Enum,
                        ..
                    }
                )
                && field.classification != GraphqlSemanticClassification::Secret
                && field.export == GraphqlSemanticExport::Exportable
        });
        if !eligible || !labels.insert(label) {
            return Err(GraphqlSemanticError::new("semantic label field is invalid"));
        }
    }
    if let Some(version) = &entity.record_version {
        let eligible = entity.fields.iter().any(|field| {
            field.field_name == version.field
                && field.relationship.is_none()
                && matches!(
                    field.type_ref,
                    GraphqlSemanticTypeRef::Named {
                        kind: GraphqlSemanticTypeKind::Scalar,
                        ..
                    }
                )
        });
        if !eligible {
            return Err(GraphqlSemanticError::new(
                "semantic record version field is invalid",
            ));
        }
    }
    Ok(())
}

// Root wrappers inherit the entity result boundary. Reverse reachability
// visits each relationship once; cycles without an exportable field never
// become exportable merely because their relationship fields are public.
fn exportable_entity_results(entities: &[GraphqlEntitySemanticMetadata]) -> BTreeSet<String> {
    let mut exportable = BTreeSet::new();
    let mut parents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entity in entities {
        if entity.default_classification == GraphqlSemanticClassification::Secret {
            continue;
        }
        for field in entity.fields.iter().filter(|field| {
            field.selectable
                && field.export == GraphqlSemanticExport::Exportable
                && field.classification != GraphqlSemanticClassification::Secret
        }) {
            if let Some(relation) = &field.relationship {
                parents
                    .entry(relation.target.clone())
                    .or_default()
                    .push(entity.entity_name.clone());
            } else {
                // Disclosure is independent of compiler type support. An
                // unsupported public terminal must still fail readiness,
                // rather than being silently classified as nonexportable.
                exportable.insert(entity.entity_name.clone());
            }
        }
    }
    let mut pending = exportable.iter().cloned().collect::<VecDeque<_>>();
    while let Some(target) = pending.pop_front() {
        for parent in parents.get(&target).into_iter().flatten() {
            if exportable.insert(parent.clone()) {
                pending.push_back(parent.clone());
            }
        }
    }
    exportable
}

/// Orders entities by name and merges publicly equal copies into one.
///
/// Public equality ignores the host-only input members, so merging must carry
/// them over: a deserialized copy never has any. Copies that differ publicly
/// are left for the caller to refuse.
fn normalize_composed_entities(
    entities: impl IntoIterator<Item = GraphqlEntitySemanticMetadata>,
) -> Result<Vec<GraphqlEntitySemanticMetadata>, GraphqlSemanticError> {
    let mut entities = entities.into_iter().collect::<Vec<_>>();
    for entity in &mut entities {
        for member in &mut entity.generated_input_members {
            if let Some(input) = &mut member.filter_input {
                input.normalize();
            }
        }
        for field in &mut entity.fields {
            if let Some(input) = &mut field.filter_input {
                input.normalize();
            }
        }
    }

    entities.sort_by(|left, right| left.entity_name.cmp(&right.entity_name));
    let mut conflict = None;
    entities.dedup_by(|copy, kept| {
        if copy != kept {
            return false;
        }
        let members = std::mem::take(&mut copy.generated_input_members);
        if !merge_generated_input_members(&mut kept.generated_input_members, members) {
            conflict.get_or_insert_with(|| {
                // Name only the public entity, never an undisclosed member.
                GraphqlSemanticError::entity_conflict(
                    HIDDEN_MEMBER_CONFLICT,
                    format!("{:?}", kept.entity_name),
                )
            });
        }
        true
    });
    conflict.map_or(Ok(entities), Err)
}

/// Adds one copy's host-only input members to those already kept, and returns
/// whether the two agree.
///
/// Members are compared per input object. An input that only one copy lists is
/// taken from that copy, because an absent input says nothing about its
/// members. An input that both list is a complete statement in each, as SDL
/// checks treat every unlisted member as undescribed, so both must list the
/// same members with the same types. Only an optional filter contract may be
/// missing from one of them, and it is then taken from the other.
fn merge_generated_input_members(
    kept: &mut Vec<GraphqlGeneratedInputMember>,
    copy: Vec<GraphqlGeneratedInputMember>,
) -> bool {
    if kept.is_empty() {
        *kept = copy;
        return true;
    }
    // Kept members by input object and field, until the copy restates them.
    let mut unstated = BTreeMap::<String, BTreeMap<String, usize>>::new();
    for (index, member) in kept.iter().enumerate() {
        unstated
            .entry(member.input_type.clone())
            .or_default()
            .insert(member.field_name.clone(), index);
    }
    let mut restated = BTreeSet::new();
    for member in copy {
        let Some(fields) = unstated.get_mut(&member.input_type) else {
            kept.push(member);
            continue;
        };
        let Some(index) = fields.remove(&member.field_name) else {
            return false;
        };
        let existing = &mut kept[index];
        if existing.kind != member.kind
            || existing.type_ref != member.type_ref
            || existing.required != member.required
        {
            return false;
        }
        match (&existing.filter_input, member.filter_input) {
            (Some(existing), Some(copy)) if *existing != copy => return false,
            (None, Some(copy)) => existing.filter_input = Some(copy),
            _ => {}
        }
        restated.insert(member.input_type);
    }
    restated.iter().all(|input| unstated[input].is_empty())
}

fn validate_operation(
    operation: &GraphqlSemanticOperationDescriptor,
) -> Result<(), GraphqlSemanticError> {
    validate_operation_structure(operation)?;
    if !valid_fingerprint(&operation.fingerprint)
        || operation.compute_fingerprint()? != operation.fingerprint
    {
        return Err(GraphqlSemanticError::new(
            "semantic operation fingerprint is stale",
        ));
    }
    Ok(())
}

fn validate_operation_structure(
    operation: &GraphqlSemanticOperationDescriptor,
) -> Result<(), GraphqlSemanticError> {
    if !valid_graphql_name(&operation.field_name) {
        return Err(GraphqlSemanticError::new(
            "semantic operation name is invalid",
        ));
    }
    validate_semantic_description(&operation.description)?;
    if !operation.is_exposed {
        return Err(GraphqlSemanticError::new(
            "semantic operation is not publicly exposed",
        ));
    }
    if operation.arguments.len() > MAXIMUM_ARGUMENTS {
        return Err(GraphqlSemanticError::new(
            "semantic operation has too many arguments",
        ));
    }
    validate_arguments(&operation.arguments)?;
    operation.result_type.validate(0)?;
    if let Some(disclosure) = operation.result_disclosure {
        if disclosure.classification == GraphqlSemanticClassification::Secret
            && disclosure.export != GraphqlSemanticExport::NeverExport
        {
            return Err(GraphqlSemanticError::new(
                "secret semantic operation result is exportable",
            ));
        }
        if disclosure.maximum_items.is_some_and(|maximum| maximum == 0) {
            return Err(GraphqlSemanticError::new(
                "semantic operation result bound is invalid",
            ));
        }
        if disclosure.maximum_items.is_some()
            && (!operation.result_type.is_list()
                || !matches!(
                    operation.result_type.leaf_kind(),
                    Some(GraphqlSemanticTypeKind::Scalar | GraphqlSemanticTypeKind::Enum)
                ))
        {
            return Err(GraphqlSemanticError::new(
                "semantic operation result bound is incompatible",
            ));
        }
        if disclosure.export == GraphqlSemanticExport::Exportable
            && operation.result_type.is_list()
            && matches!(
                operation.result_type.leaf_kind(),
                Some(GraphqlSemanticTypeKind::Scalar | GraphqlSemanticTypeKind::Enum)
            )
            && disclosure.maximum_items.is_none()
        {
            return Err(GraphqlSemanticError::new(
                "exportable semantic scalar-list result is unbounded",
            ));
        }
    }
    if operation.source == GraphqlSemanticOperationSource::Custom
        && matches!(
            operation.result_type.leaf_kind(),
            Some(GraphqlSemanticTypeKind::Scalar | GraphqlSemanticTypeKind::Enum)
        )
        && operation.result_disclosure.is_none()
    {
        return Err(GraphqlSemanticError::new(
            "custom scalar result lacks disclosure metadata",
        ));
    }
    match (&operation.subscription_observation, operation.kind) {
        (Some(observation), GraphqlOperationKind::Subscription) => {
            validate_subscription_observation(observation)?;
        }
        (Some(_), _) => {
            return Err(GraphqlSemanticError::new(
                "non-subscription operation has observation metadata",
            ));
        }
        (None, _) => {}
    }
    match (operation.ai_mutation_execution, operation.kind) {
        (Some(_), GraphqlOperationKind::Mutation)
        | (None, GraphqlOperationKind::Query)
        | (None, GraphqlOperationKind::Subscription) => {}
        (Some(_), _) => {
            return Err(GraphqlSemanticError::new(
                "non-mutation operation has AI mutation execution policy",
            ));
        }
        (None, GraphqlOperationKind::Mutation) => {
            return Err(GraphqlSemanticError::new(
                "mutation operation lacks AI execution policy",
            ));
        }
    }
    match operation.source {
        GraphqlSemanticOperationSource::Generated
            if operation.generated_category.is_none()
                || operation
                    .generated_entity_name
                    .as_deref()
                    .is_none_or(|name| !valid_graphql_name(name)) =>
        {
            return Err(GraphqlSemanticError::new(
                "semantic operation source is invalid",
            ));
        }
        GraphqlSemanticOperationSource::Custom
            if operation.generated_category.is_some()
                || operation.generated_entity_name.is_some() =>
        {
            return Err(GraphqlSemanticError::new(
                "semantic operation source is invalid",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn validate_subscription_observation(
    observation: &GraphqlSubscriptionObservationDescriptor,
) -> Result<(), GraphqlSemanticError> {
    let bounded = match (
        observation.maximum_duration_seconds,
        observation.maximum_events,
    ) {
        (Some(duration), Some(events)) if duration > 0 && events > 0 => true,
        (None, None) => false,
        _ => {
            return Err(GraphqlSemanticError::new(
                "subscription observation bounds are invalid",
            ));
        }
    };
    if observation.replay_mode == GraphqlSubscriptionReplayMode::ReplayThenLive && !bounded {
        return Err(GraphqlSemanticError::new(
            "replayable subscription observation is unbounded",
        ));
    }
    if observation.condition_fields.len() > MAXIMUM_FIELDS_PER_ENTITY
        || observation
            .condition_fields
            .windows(2)
            .any(|pair| pair[0].field_name >= pair[1].field_name)
    {
        return Err(GraphqlSemanticError::new(
            "subscription condition fields are not canonical",
        ));
    }
    for field in &observation.condition_fields {
        if !valid_graphql_name(&field.field_name) || field.operators.is_empty() {
            return Err(GraphqlSemanticError::new(
                "subscription condition field is invalid",
            ));
        }
        validate_sorted_unique(&field.operators)?;
    }
    Ok(())
}

fn validate_arguments(
    arguments: &[GraphqlSemanticArgumentDescriptor],
) -> Result<(), GraphqlSemanticError> {
    let mut names = BTreeSet::new();
    for argument in arguments {
        if !valid_graphql_name(&argument.graphql_name) || !names.insert(&argument.graphql_name) {
            return Err(GraphqlSemanticError::new(
                "semantic argument identity is invalid",
            ));
        }
        validate_semantic_description(&argument.description)?;
        argument.type_ref.validate(0)?;
    }
    Ok(())
}

/// Validates one public semantic description: trimmed, non-empty, at most
/// 1024 bytes, and free of control and directional-formatting characters.
///
/// This is the single rule shared by generated, handwritten and runtime
/// metadata, so a description accepted here is valid in every catalogue.
///
/// # Errors
///
/// Returns a content-free error for an invalid description.
pub fn validate_semantic_description(value: &str) -> Result<(), GraphqlSemanticError> {
    let invalid_character = |character: char| {
        character.is_control()
            || matches!(
                character,
                '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
            )
    };
    if value.trim().is_empty()
        || value.trim() != value
        || value.len() > MAXIMUM_DESCRIPTION_BYTES
        || value.chars().any(invalid_character)
    {
        return Err(GraphqlSemanticError::new("semantic description is invalid"));
    }
    Ok(())
}

fn validate_sorted_unique<T: Ord>(values: &[T]) -> Result<(), GraphqlSemanticError> {
    if values.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(GraphqlSemanticError::new(
            "semantic capability set is not canonical",
        ));
    }
    Ok(())
}

fn valid_graphql_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'A'..=b'Z' | b'a'..=b'z' | b'_'))
        && bytes.all(|byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn valid_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_collection_bound(
    field: &GraphqlSemanticFieldMetadata,
    relationship: &GraphqlSemanticRelationshipDescriptor,
) -> Result<(), GraphqlSemanticError> {
    match (
        relationship.cardinality,
        relationship.collection_bound.as_ref(),
    ) {
        (GraphqlSemanticRelationshipCardinality::One, None) => Ok(()),
        (GraphqlSemanticRelationshipCardinality::One, Some(_)) => Err(GraphqlSemanticError::new(
            "one-to-one relationship cannot declare a collection bound",
        )),
        (GraphqlSemanticRelationshipCardinality::Many, None) => Err(GraphqlSemanticError::new(
            "semantic relationship collection bound is missing",
        )),
        (
            GraphqlSemanticRelationshipCardinality::Many,
            Some(GraphqlSemanticCollectionBound::Pageable { argument_name }),
        ) => {
            if !valid_graphql_name(argument_name)
                || !relationship
                    .arguments
                    .iter()
                    .any(|argument| argument.graphql_name == *argument_name)
            {
                return Err(GraphqlSemanticError::new(
                    "pageable collection argument is absent",
                ));
            }
            if !has_positive_list_bound(&field.type_ref) {
                return Err(GraphqlSemanticError::new(
                    "semantic relationship collection is unbounded",
                ));
            }
            Ok(())
        }
        (
            GraphqlSemanticRelationshipCardinality::Many,
            Some(GraphqlSemanticCollectionBound::ServerFixed { maximum_items }),
        ) => {
            if *maximum_items == 0 {
                return Err(GraphqlSemanticError::new("semantic list bound is invalid"));
            }
            if relationship
                .arguments
                .iter()
                .any(|argument| is_declared_page_argument_name(&argument.graphql_name))
            {
                return Err(GraphqlSemanticError::new(
                    "server-fixed collection cannot declare a paging argument",
                ));
            }
            match &field.type_ref {
                GraphqlSemanticTypeRef::List {
                    maximum_items: Some(declared),
                    ..
                } if *declared == *maximum_items => Ok(()),
                _ => Err(GraphqlSemanticError::new(
                    "server-fixed collection bound does not match the list ceiling",
                )),
            }
        }
    }
}

fn is_declared_page_argument_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("page")
        || name.eq_ignore_ascii_case("pagination")
        || name.eq_ignore_ascii_case("window")
        || name.eq_ignore_ascii_case("limit")
        || name.eq_ignore_ascii_case("first")
        || name.eq_ignore_ascii_case("groupLimit")
}

fn has_positive_list_bound(type_ref: &GraphqlSemanticTypeRef) -> bool {
    match type_ref {
        GraphqlSemanticTypeRef::List { maximum_items, .. } => {
            maximum_items.is_some_and(|limit| limit > 0)
        }
        GraphqlSemanticTypeRef::Named { .. } => false,
    }
}

/// Parses a public GraphQL type signature into the closed semantic type model.
///
/// # Errors
///
/// Returns an error for malformed or unsupported type syntax, or for a
/// signature with more than 16 nested lists.
pub fn parse_graphql_type(value: &str) -> Result<GraphqlSemanticTypeRef, GraphqlSemanticError> {
    let mut current = value;
    let mut list_wrappers = Vec::new();
    loop {
        let trimmed = current.trim();
        let (inner, nullable) = match trimmed.strip_suffix('!') {
            Some(stripped) => (stripped.trim(), false),
            None => (trimmed, true),
        };
        if inner.ends_with('!') {
            return Err(GraphqlSemanticError::new(
                "semantic GraphQL type is invalid",
            ));
        }
        if let Some(element) = inner.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            if list_wrappers.len() == MAXIMUM_TYPE_LIST_DEPTH {
                return Err(GraphqlSemanticError::new(type_ref::NESTING_INVALID));
            }
            list_wrappers.push(nullable);
            current = element;
            continue;
        }
        if !valid_graphql_name(inner) {
            return Err(GraphqlSemanticError::new(
                "semantic GraphQL type is invalid",
            ));
        }
        let kind = match inner {
            "BigInt" | "Boolean" | "Bytes" | "Date" | "DateTime" | "Decimal" | "Float" | "ID"
            | "Int" | "JSON" | "Time" | "UUID" | "Upload" | "String" => {
                GraphqlSemanticTypeKind::Scalar
            }
            _ => GraphqlSemanticTypeKind::Object,
        };
        let mut parsed = GraphqlSemanticTypeRef::named(inner, kind, nullable);
        for list_nullable in list_wrappers.into_iter().rev() {
            parsed = GraphqlSemanticTypeRef::list(list_nullable, None, parsed);
        }
        return Ok(parsed);
    }
}

pub(crate) fn canonical_json_bytes(value: &serde_json::Value) -> Vec<u8> {
    crate::canonical::canonical_json_bytes(value)
}

fn hex_sha256(value: &[u8]) -> String {
    crate::canonical::hex_sha256(value)
}

#[cfg(test)]
mod hidden_member_tests;

#[cfg(test)]
mod entity_source_tests {
    use super::*;

    #[test]
    fn parse_graphql_type_rejects_repeated_non_null_and_bounds_list_nesting() {
        assert_eq!(
            parse_graphql_type("String!").unwrap(),
            GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false)
        );
        assert!(parse_graphql_type("[String!]!").is_ok());
        for malformed in [
            "String!!",
            "String ! !",
            "[Int]!!!",
            "[String!!]",
            "[String]!!",
        ] {
            assert!(
                parse_graphql_type(malformed).is_err(),
                "expected malformed type {malformed:?} to be rejected"
            );
        }
        let nested = |depth| format!("{}String!{}", "[".repeat(depth), "]".repeat(depth));
        let parsed = parse_graphql_type(&nested(MAXIMUM_TYPE_LIST_DEPTH)).unwrap();
        let mut current = &parsed;
        let mut unwrapped = 0_usize;
        while let GraphqlSemanticTypeRef::List { item, .. } = current {
            unwrapped += 1;
            current = item;
        }
        assert_eq!(unwrapped, MAXIMUM_TYPE_LIST_DEPTH);
        assert_eq!(
            *current,
            GraphqlSemanticTypeRef::named("String", GraphqlSemanticTypeKind::Scalar, false)
        );
        for depth in [65_usize, 200_usize] {
            assert!(parse_graphql_type(&nested(depth)).is_err());
        }
    }

    #[test]
    fn distinct_rust_types_cannot_share_identical_semantic_declarations() {
        struct RegisteredRecord;
        struct DifferentRecord;

        let declaration = Box::leak(Box::new(GraphqlEntitySemanticMetadata {
            entity_name: "Record".into(),
            description: "Record result.".into(),
            default_classification: GraphqlSemanticClassification::Public,
            fields: Box::new([]),
            label_fields: Vec::new(),
            record_version: None,
            generated_input_members: Vec::new(),
        }));
        let operations = GraphqlOperationCatalog::compose([]);
        let error = GraphqlSemanticCatalog::compose_with_custom_sources(
            [GraphqlSemanticEntitySource::of::<RegisteredRecord>(
                declaration,
            )],
            [GraphqlSemanticEntitySource::of::<DifferentRecord>(
                declaration,
            )],
            &operations,
            [],
            |entity| entity,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("Record"), "{error}");
        assert!(
            error.contains(std::any::type_name::<RegisteredRecord>()),
            "{error}"
        );
        assert!(
            error.contains(std::any::type_name::<DifferentRecord>()),
            "{error}"
        );
    }
}

#[cfg(test)]
mod filter_contract_tests {
    use super::*;
    fn eq_input() -> GraphqlSemanticFilterInputMetadata {
        GraphqlSemanticFilterInputMetadata::new(
            GraphqlSemanticTypeRef::named(
                "StringFilterInput",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
            filter_scalar("String", false),
            vec![GraphqlSemanticFilterInputOperator {
                graphql_name: "eq".into(),
                operator: GraphqlSemanticFilterOperator::Equal,
                operand_type: filter_scalar("String", true),
            }],
            Vec::new(),
        )
        .unwrap()
    }

    #[test]
    fn operator_authority_rejects_record_aliases_wrong_objects_and_unused_auxiliary_types() {
        let input = eq_input();
        input.validate().unwrap();
        let mut alias = input.clone();
        alias.operators[0].graphql_name = "privateId".into();
        assert!(alias.validate().is_err());
        let mut object = input.clone();
        object.operators[0].operand_type =
            GraphqlSemanticTypeRef::named("PrivateRecord", GraphqlSemanticTypeKind::Object, true);
        assert!(object.validate().is_err());
        let mut extra = input.clone();
        extra
            .input_objects
            .push(GraphqlSemanticFilterOperandObject {
                graphql_name: "PrivateRecord".into(),
                fields: Vec::new(),
            });
        assert!(extra.validate().is_err());
        let mut duplicate = input.clone();
        duplicate.operators.push(duplicate.operators[0].clone());
        assert!(duplicate.validate().is_err());
        let mut alias_duplicate = input.clone();
        let mut alias = alias_duplicate.operators[0].clone();
        alias.graphql_name = "Eq".into();
        alias_duplicate.operators.insert(0, alias);
        assert!(alias_duplicate.validate().is_err());
        let second = GraphqlSemanticFilterInputOperator {
            graphql_name: "isNull".into(),
            operator: GraphqlSemanticFilterOperator::IsNull,
            operand_type: filter_scalar("Boolean", true),
        };
        let normalized = GraphqlSemanticFilterInputMetadata::new(
            input.type_ref.clone(),
            input.value_type.clone(),
            vec![second.clone(), input.operators[0].clone()],
            Vec::new(),
        )
        .unwrap();
        let mut noncanonical = normalized.clone();
        noncanonical.operators.reverse();
        assert!(noncanonical.validate().is_err());
        assert_eq!(
            normalized,
            GraphqlSemanticFilterInputMetadata::new(
                input.type_ref,
                input.value_type,
                vec![input.operators[0].clone(), second],
                Vec::new()
            )
            .unwrap()
        );
    }

    #[test]
    fn typed_auxiliary_shapes_reject_private_extras_cycles_and_noncanonical_wire_data() {
        let object = GraphqlSemanticFilterOperandObject {
            graphql_name: "SimilarityInput".into(),
            fields: vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "value".into(),
                description: "Exact string operand.".into(),
                type_ref: filter_scalar("String", false),
            }],
        };
        let input = GraphqlSemanticFilterInputMetadata::new(
            GraphqlSemanticTypeRef::named(
                "StringFilterInput",
                GraphqlSemanticTypeKind::Object,
                true,
            ),
            filter_scalar("String", false),
            vec![GraphqlSemanticFilterInputOperator {
                graphql_name: "similar".into(),
                operator: GraphqlSemanticFilterOperator::Similar,
                operand_type: GraphqlSemanticTypeRef::named(
                    "SimilarityInput",
                    GraphqlSemanticTypeKind::Object,
                    true,
                ),
            }],
            vec![object],
        )
        .unwrap();
        let mut extra = input.clone();
        extra.input_objects[0]
            .fields
            .push(GraphqlSemanticArgumentDescriptor {
                graphql_name: "privateId".into(),
                description: "Forbidden record input.".into(),
                type_ref: filter_scalar("String", true),
            });
        assert!(extra.validate().is_err());
        let mut cycle = input.clone();
        cycle.input_objects[0].fields[0].type_ref = GraphqlSemanticTypeRef::named(
            "SimilarityInput",
            GraphqlSemanticTypeKind::Object,
            false,
        );
        assert!(cycle.validate().is_err());
        let decoded: GraphqlSemanticFilterInputMetadata =
            serde_json::from_value(serde_json::to_value(&input).unwrap()).unwrap();
        decoded.validate().unwrap();
        let mut payload = serde_json::to_value(input).unwrap();
        payload["input_objects"][0]["unknown"] = serde_json::json!(true);
        assert!(serde_json::from_value::<GraphqlSemanticFilterInputMetadata>(payload).is_err());
    }

    #[test]
    fn catalogue_requires_filter_contract_and_rejects_stale_or_old_wire_payloads() {
        let field = GraphqlSemanticFieldMetadata {
            field_name: "id".into(),
            description: "Public identifier.".into(),
            type_ref: filter_scalar("String", false),
            selectable: true,
            filter_operators: vec![GraphqlSemanticFilterOperator::Equal],
            filter_input: Some(eq_input()),
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: false,
        };
        let entity = GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Record".into(),
            description: "Public record.".into(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![field].into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
        };
        let catalog = GraphqlSemanticCatalog::compose_descriptors([entity], []).unwrap();
        let payload = catalog.extension_payload().unwrap();
        assert_eq!(
            GraphqlSemanticCatalog::from_extension_payload(payload.clone()).unwrap(),
            catalog
        );
        let mut old = payload.clone();
        old["version"] = serde_json::json!(2);
        assert!(GraphqlSemanticCatalog::from_extension_payload(old).is_err());
        let mut missing = payload.clone();
        missing["entities"][0]["fields"][0]
            .as_object_mut()
            .unwrap()
            .remove("filter_input");
        assert!(GraphqlSemanticCatalog::from_extension_payload(missing).is_err());
        let mut forged = payload;
        forged["entities"][0]["fields"][0]["filter_input"]["operators"][0]["graphql_name"] =
            serde_json::json!("privateId");
        assert!(GraphqlSemanticCatalog::from_extension_payload(forged).is_err());
    }

    #[test]
    fn hidden_filter_contract_is_checked_and_stays_host_only() {
        let input = eq_input();
        let mut entity = GraphqlEntitySemanticMetadata {
            entity_name: "Record".into(),
            description: "Public record.".into(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: Box::default(),
            label_fields: Vec::new(),
            record_version: None,
            generated_input_members: vec![GraphqlGeneratedInputMember {
                kind: GraphqlGeneratedInputKind::Where,
                input_type: "RecordWhereInput".into(),
                field_name: "hiddenTag".into(),
                type_ref: input.type_ref.clone(),
                required: false,
                filter_input: Some(input.clone()),
            }],
        };
        let catalog = GraphqlSemanticCatalog::compose_descriptors([entity.clone()], []).unwrap();
        assert!(!format!("{:?}", entity.generated_input_members).contains("StringFilterInput"));
        let mut public = entity.clone();
        public.generated_input_members.clear();
        let public = GraphqlSemanticCatalog::compose_descriptors([public], []).unwrap();
        assert_eq!(catalog.fingerprint, public.fingerprint);
        assert_eq!(
            catalog.extension_payload().unwrap(),
            public.extension_payload().unwrap()
        );
        assert_eq!(
            serde_json::to_value(&catalog).unwrap(),
            serde_json::to_value(&public).unwrap()
        );

        entity.generated_input_members[0]
            .filter_input
            .as_mut()
            .unwrap()
            .operators[0]
            .graphql_name = "bad".into();
        assert!(validate_entity(&entity).is_err());
        entity.generated_input_members[0].filter_input = Some(input.clone());
        entity.generated_input_members[0].type_ref = filter_scalar("String", true);
        assert!(validate_entity(&entity).is_err());
        entity.generated_input_members[0].type_ref = input.type_ref;
        entity.generated_input_members[0].filter_input = None;
        validate_entity(&entity).expect("older producers may omit the optional contract");
        entity.generated_input_members[0].kind = GraphqlGeneratedInputKind::Create;
        entity.generated_input_members[0].input_type = "CreateRecordInput".into();
        validate_entity(&entity).unwrap();
        entity.generated_input_members[0].filter_input = Some(eq_input());
        assert!(validate_entity(&entity).is_err());
    }

    #[test]
    fn public_catalogue_equality_excludes_generated_input_contracts() {
        let entity = GraphqlEntitySemanticMetadata {
            entity_name: "Record".into(),
            description: "Public record.".into(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: Vec::new().into_boxed_slice(),
            label_fields: Vec::new(),
            record_version: None,
            generated_input_members: vec![GraphqlGeneratedInputMember {
                kind: GraphqlGeneratedInputKind::OrderBy,
                input_type: "RecordOrderByInput".into(),
                field_name: "LabelLength".into(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "OrderDirection",
                    GraphqlSemanticTypeKind::Enum,
                    true,
                ),
                required: false,
                filter_input: None,
            }],
        };
        let catalog = GraphqlSemanticCatalog::compose_descriptors([entity], []).unwrap();
        let decoded =
            GraphqlSemanticCatalog::from_extension_payload(catalog.extension_payload().unwrap())
                .unwrap();
        assert!(decoded.entities[0].generated_input_members.is_empty());
        assert_eq!(decoded.fingerprint, catalog.fingerprint);
        assert_eq!(decoded, catalog);
        let mut different = decoded.entities[0].clone();
        different.description = "Another public description.".into();
        assert_ne!(different, catalog.entities[0]);
    }

    #[test]
    fn record_version_is_omitted_when_absent_and_must_name_a_scalar_field() {
        let field = |name: &str, scalar: &str| GraphqlSemanticFieldMetadata {
            field_name: name.into(),
            description: "Public field.".into(),
            type_ref: filter_scalar(scalar, false),
            selectable: true,
            filter_operators: vec![GraphqlSemanticFilterOperator::Equal],
            filter_input: Some(eq_input()),
            sortable: false,
            groupable: false,
            aggregate_operators: Vec::new(),
            aggregate_value_kind: None,
            relationship: None,
            classification: GraphqlSemanticClassification::Internal,
            export: GraphqlSemanticExport::Exportable,
            has_field_policy: false,
        };
        let entity = |record_version| GraphqlEntitySemanticMetadata {
            generated_input_members: Vec::new(),
            entity_name: "Record".into(),
            description: "Public record.".into(),
            default_classification: GraphqlSemanticClassification::Internal,
            fields: vec![field("id", "String"), field("rowVersion", "Int")].into_boxed_slice(),
            label_fields: Vec::new(),
            record_version,
        };
        let unversioned = GraphqlSemanticCatalog::compose_descriptors([entity(None)], []).unwrap();
        let payload = unversioned.extension_payload().unwrap();
        assert!(payload["entities"][0].get("record_version").is_none());

        let managed = GraphqlRecordVersionMetadata {
            field: "rowVersion".into(),
            mode: GraphqlRecordVersionMode::Managed,
        };
        let versioned =
            GraphqlSemanticCatalog::compose_descriptors([entity(Some(managed.clone()))], [])
                .unwrap();
        let payload = versioned.extension_payload().unwrap();
        assert_eq!(
            payload["entities"][0]["record_version"],
            serde_json::json!({"field": "rowVersion", "mode": "managed"})
        );
        assert_eq!(
            GraphqlSemanticCatalog::from_extension_payload(payload).unwrap(),
            versioned
        );
        assert_ne!(versioned.fingerprint, unversioned.fingerprint);

        let missing = GraphqlRecordVersionMetadata {
            field: "absent".into(),
            ..managed
        };
        assert!(GraphqlSemanticCatalog::compose_descriptors([entity(Some(missing))], []).is_err());
    }

    #[test]
    fn compact_encoding_scales_past_200_entities_under_one_mib_and_fails_closed() {
        let string_filter = GraphqlSemanticFilterInputMetadata::new(
            GraphqlSemanticTypeRef::named("StringFilter", GraphqlSemanticTypeKind::Object, true),
            filter_scalar("String", false),
            vec![
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "eq".into(),
                    operator: GraphqlSemanticFilterOperator::Equal,
                    operand_type: filter_scalar("String", true),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "ne".into(),
                    operator: GraphqlSemanticFilterOperator::NotEqual,
                    operand_type: filter_scalar("String", true),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "inList".into(),
                    operator: GraphqlSemanticFilterOperator::In,
                    operand_type: GraphqlSemanticTypeRef::list(
                        true,
                        None,
                        filter_scalar("String", false),
                    ),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "notIn".into(),
                    operator: GraphqlSemanticFilterOperator::NotIn,
                    operand_type: GraphqlSemanticTypeRef::list(
                        true,
                        None,
                        filter_scalar("String", false),
                    ),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "contains".into(),
                    operator: GraphqlSemanticFilterOperator::Contains,
                    operand_type: filter_scalar("String", true),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "startsWith".into(),
                    operator: GraphqlSemanticFilterOperator::StartsWith,
                    operand_type: filter_scalar("String", true),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "endsWith".into(),
                    operator: GraphqlSemanticFilterOperator::EndsWith,
                    operand_type: filter_scalar("String", true),
                },
                GraphqlSemanticFilterInputOperator {
                    graphql_name: "isNull".into(),
                    operator: GraphqlSemanticFilterOperator::IsNull,
                    operand_type: filter_scalar("Boolean", true),
                },
            ],
            Vec::new(),
        )
        .unwrap();
        let filter_ops: Vec<_> = string_filter
            .operators
            .iter()
            .map(|op| op.operator)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut entities = Vec::with_capacity(220);
        let mut operations = Vec::with_capacity(220 * 6);
        for index in 0..220 {
            let entity_name = format!("CatalogEntity{index:03}");
            let fields = (0..8)
                .map(|field_idx| GraphqlSemanticFieldMetadata {
                    field_name: format!("field{field_idx}"),
                    description: format!("Field {field_idx} of {entity_name}."),
                    type_ref: filter_scalar("String", field_idx > 0),
                    selectable: true,
                    filter_operators: filter_ops.clone(),
                    filter_input: Some(string_filter.clone()),
                    sortable: field_idx < 4,
                    groupable: field_idx < 2,
                    aggregate_operators: vec![GraphqlAggregateOperator::Count],
                    aggregate_value_kind: Some(GraphqlAggregateValueKind::Count),
                    relationship: None,
                    classification: GraphqlSemanticClassification::Internal,
                    export: GraphqlSemanticExport::Exportable,
                    has_field_policy: false,
                })
                .collect::<Vec<_>>();
            entities.push(GraphqlEntitySemanticMetadata {
                entity_name: entity_name.clone(),
                description: format!("Generated semantic entity {index:03}."),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: fields.into_boxed_slice(),
                generated_input_members: Vec::new(),
                label_fields: vec!["field0".into()],
                record_version: None,
            });
            for (suffix, kind) in [
                ("get", GraphqlOperationKind::Query),
                ("list", GraphqlOperationKind::Query),
                ("count", GraphqlOperationKind::Query),
                ("create", GraphqlOperationKind::Mutation),
                ("update", GraphqlOperationKind::Mutation),
                ("delete", GraphqlOperationKind::Mutation),
            ] {
                let mut op = GraphqlSemanticOperationDescriptor::custom(
                    kind,
                    format!("{suffix}{entity_name}"),
                    format!("Execute {suffix} on {entity_name}."),
                    vec![
                        GraphqlSemanticArgumentDescriptor {
                            graphql_name: "where".into(),
                            description: "Filter criteria.".into(),
                            type_ref: GraphqlSemanticTypeRef::named(
                                format!("{entity_name}WhereInput"),
                                GraphqlSemanticTypeKind::Object,
                                true,
                            ),
                        },
                        GraphqlSemanticArgumentDescriptor {
                            graphql_name: "limit".into(),
                            description: "Maximum rows to return.".into(),
                            type_ref: filter_scalar("Int", true),
                        },
                    ],
                    GraphqlSemanticTypeRef::named(
                        entity_name.clone(),
                        GraphqlSemanticTypeKind::Object,
                        true,
                    ),
                    true,
                )
                .unwrap();
                if kind == GraphqlOperationKind::Mutation {
                    op.ai_mutation_execution = Some(AiMutationExecutionPolicy::Prohibited);
                    op.fingerprint = op.compute_fingerprint().unwrap();
                }
                operations.push(op);
            }
        }

        let catalog = GraphqlSemanticCatalog::compose_descriptors(entities, operations).unwrap();
        let inline_bytes = serde_json::to_vec(&catalog).unwrap().len();
        assert!(
            inline_bytes > 1024 * 1024,
            "220 entities inline JSON ({inline_bytes} bytes) must exceed 1 MiB to exercise scaling"
        );

        let payload = catalog.extension_payload().unwrap();
        assert_eq!(payload["encoding"], "compact-v1");
        let compact_bytes = serde_json::to_vec(&payload).unwrap().len();
        assert!(
            compact_bytes < 1024 * 1024,
            "220 entities compact JSON ({compact_bytes} bytes) must fit comfortably under 1 MiB"
        );

        let decoded = GraphqlSemanticCatalog::from_extension_payload(payload.clone()).unwrap();
        assert_eq!(decoded, catalog);
        assert_eq!(decoded.fingerprint, catalog.fingerprint);

        // Tamper, unknown field, unknown encoding, and out-of-range index fail closed.
        let mut unknown_field = payload.clone();
        unknown_field
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::json!(true));
        assert!(GraphqlSemanticCatalog::from_extension_payload(unknown_field).is_err());

        let mut bad_encoding = payload.clone();
        bad_encoding["encoding"] = serde_json::json!("compact-v99");
        assert!(GraphqlSemanticCatalog::from_extension_payload(bad_encoding).is_err());

        let mut bad_index = payload.clone();
        bad_index["entities"][0]["n"] = serde_json::json!(999_999);
        assert!(GraphqlSemanticCatalog::from_extension_payload(bad_index).is_err());

        let mut tampered_string = payload;
        tampered_string["strings"][0] = serde_json::json!("Tampered");
        assert!(GraphqlSemanticCatalog::from_extension_payload(tampered_string).is_err());
    }

    #[test]
    fn compact_decoder_refuses_expansion_bomb_below_wire_cap_before_allocating() {
        // Build a compact-v1 payload well below the 1 MiB wire cap (~150 KiB)
        // whose repeated argument references (`[0,0,...]`, 2 wire bytes each)
        // to a 1024-byte description string and a filter grammar would expand
        // past 50 MiB (above MAXIMUM_COMPACT_EXPANDED_BYTES).
        let long_desc = "d".repeat(MAXIMUM_DESCRIPTION_BYTES);
        let filter = eq_input();
        let arg_refs = vec![0_usize; MAXIMUM_ARGUMENTS];
        let operations = (0..200_usize)
            .map(|_| {
                serde_json::json!({
                    "k": "query",
                    "n": 0,
                    "d": 1,
                    "a": arg_refs,
                    "rt": 0
                })
            })
            .collect::<Vec<_>>();
        // Also populate unused arguments referencing the 1024-byte string to
        // ensure argument index tuples stay unexpanded until referenced.
        let payload = serde_json::json!({
            "version": GRAPHQL_SEMANTIC_CATALOG_VERSION,
            "encoding": compact::COMPACT_ENCODING_V1,
            "strings": ["fieldA", long_desc],
            "type_refs": [filter_scalar("String", false)],
            "filter_inputs": [filter],
            "arguments": [
                {"n": 0, "d": 1, "t": 0},
                {"n": 0, "d": 1, "t": 0}
            ],
            "entities": [
                {
                    "n": 0,
                    "d": 1,
                    "f": [{"n": 0, "d": 1, "t": 0, "fi": 0}]
                }
            ],
            "operations": operations,
            "fingerprint": "0".repeat(64)
        });
        let wire_bytes = serde_json::to_vec(&payload).unwrap().len();
        assert!(
            wire_bytes < compact::INLINE_EXTENSION_PAYLOAD_THRESHOLD_BYTES / 2,
            "test bomb must stay well under the 1 MiB wire cap (was {wire_bytes} bytes)"
        );

        let error = GraphqlSemanticCatalog::from_extension_payload(payload)
            .expect_err("compact expansion bomb must be refused during preflight");
        assert_eq!(
            error.message(),
            "semantic catalogue exceeds expanded memory budget"
        );
    }

    #[test]
    fn compact_decoder_preflight_refuses_oversized_compact_tables() {
        let oversized_type_refs = (0..=compact::MAXIMUM_COMPACT_TYPE_REFS)
            .map(|i| filter_scalar(&format!("T{i}"), false))
            .collect::<Vec<_>>();
        let payload = serde_json::json!({
            "version": GRAPHQL_SEMANTIC_CATALOG_VERSION,
            "encoding": compact::COMPACT_ENCODING_V1,
            "strings": ["Entity"],
            "type_refs": oversized_type_refs,
            "entities": [],
            "operations": [],
            "fingerprint": "0".repeat(64)
        });
        let error = GraphqlSemanticCatalog::from_extension_payload(payload)
            .expect_err("compact table over ceiling must be rejected");
        assert_eq!(error.message(), "semantic catalogue is too large");
    }

    fn catalog_with_unique_type_refs(unique_type_refs: usize) -> GraphqlSemanticCatalog {
        let fields_per_entity = 1024_usize;
        let entity_count = unique_type_refs.div_ceil(fields_per_entity);
        let mut entities = Vec::with_capacity(entity_count);
        let mut remaining = unique_type_refs;
        let mut type_index = 0_usize;
        for entity_idx in 0..entity_count {
            let count = remaining.min(fields_per_entity);
            remaining -= count;
            let fields = (0..count)
                .map(|field_idx| {
                    let current = type_index;
                    type_index += 1;
                    GraphqlSemanticFieldMetadata {
                        field_name: format!("f{field_idx}"),
                        description: "F.".into(),
                        type_ref: GraphqlSemanticTypeRef::named(
                            format!("Ty{current}"),
                            GraphqlSemanticTypeKind::Scalar,
                            false,
                        ),
                        selectable: true,
                        filter_operators: Vec::new(),
                        filter_input: None,
                        sortable: false,
                        groupable: false,
                        aggregate_operators: Vec::new(),
                        aggregate_value_kind: None,
                        relationship: None,
                        classification: GraphqlSemanticClassification::Internal,
                        export: GraphqlSemanticExport::Exportable,
                        has_field_policy: false,
                    }
                })
                .collect::<Vec<_>>();
            entities.push(GraphqlEntitySemanticMetadata {
                entity_name: format!("E{entity_idx:03}"),
                description: "E.".into(),
                default_classification: GraphqlSemanticClassification::Internal,
                fields: fields.into_boxed_slice(),
                generated_input_members: Vec::new(),
                label_fields: Vec::new(),
                record_version: None,
            });
        }
        GraphqlSemanticCatalog::compose_descriptors(entities, []).unwrap()
    }

    #[test]
    fn compact_encoder_and_decoder_share_type_ref_boundary_in_both_directions() {
        // Exact boundary: MAXIMUM_COMPACT_TYPE_REFS encodes and decodes cleanly.
        let at_limit = catalog_with_unique_type_refs(compact::MAXIMUM_COMPACT_TYPE_REFS);
        let compact_payload = at_limit
            .compact_extension_payload()
            .expect("catalogue at exact compact type_ref limit must encode");
        assert_eq!(compact_payload["encoding"], compact::COMPACT_ENCODING_V1);
        assert_eq!(
            compact_payload["type_refs"].as_array().unwrap().len(),
            compact::MAXIMUM_COMPACT_TYPE_REFS
        );
        let decoded = GraphqlSemanticCatalog::from_extension_payload(compact_payload)
            .expect("encoded compact payload at exact limit must decode");
        assert_eq!(decoded.fingerprint, at_limit.fingerprint);
        assert_eq!(decoded, at_limit);

        // One past boundary: encoder refuses compact emission rather than
        // emitting a payload its own decoder would reject.
        let over_limit = catalog_with_unique_type_refs(compact::MAXIMUM_COMPACT_TYPE_REFS + 1);
        let encode_err = over_limit
            .compact_extension_payload()
            .expect_err("catalogue past compact type_ref limit must not emit compact-v1");
        assert_eq!(
            encode_err.message(),
            "semantic catalogue exceeds compact encoding limits"
        );
        let default_err = over_limit
            .extension_payload()
            .expect_err("inline exceeds 1 MiB and compact bounds cannot be met");
        assert_eq!(
            default_err.message(),
            "semantic catalogue exceeds compact encoding limits"
        );
    }

    #[cfg(feature = "router-protocol")]
    #[test]
    fn raised_carrier_limit_falls_back_to_inline_when_compact_bounds_exceeded() {
        let over_limit = catalog_with_unique_type_refs(compact::MAXIMUM_COMPACT_TYPE_REFS + 1);
        let inline_bytes = serde_json::to_vec(&over_limit).unwrap().len();
        assert!(
            inline_bytes > compact::INLINE_EXTENSION_PAYLOAD_THRESHOLD_BYTES,
            "inline payload ({inline_bytes} bytes) should exceed 1 MiB"
        );
        assert!(
            inline_bytes < graphql_orm_router_protocol::MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES,
            "inline payload ({inline_bytes} bytes) should fit under 16 MiB raised cap"
        );

        // At default 1 MiB cap, neither inline nor compact is eligible.
        let default_err = over_limit
            .router_protocol_extension_with_max_payload_bytes(
                graphql_orm_router_protocol::DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
            )
            .expect_err("1 MiB cap must reject when compact bounds cannot be met");
        assert_eq!(
            default_err.message(),
            "semantic catalogue exceeds compact encoding limits"
        );

        // At raised 16 MiB cap, encoder falls back to inline JSON so the
        // resulting extension is always decodable by from_extension_payload.
        let extension = over_limit
            .router_protocol_extension_with_max_payload_bytes(
                graphql_orm_router_protocol::MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES,
            )
            .expect("raised carrier budget must allow inline fallback");
        assert!(
            extension.payload.get("encoding").is_none(),
            "fallback payload should use legacy inline layout"
        );
        let decoded = GraphqlSemanticCatalog::from_extension_payload(extension.payload)
            .expect("inline fallback extension must decode cleanly");
        assert_eq!(decoded.fingerprint, over_limit.fingerprint);
        assert_eq!(decoded, over_limit);
    }

    #[test]
    fn streaming_catalogue_fingerprint_matches_materialized_canonical_json() {
        #[derive(Serialize)]
        struct PrePrOperationFingerprintInput<'a> {
            kind: GraphqlOperationKind,
            field_name: &'a str,
            source: GraphqlSemanticOperationSource,
            generated_category: Option<GeneratedGraphqlOperationCategory>,
            generated_entity_name: &'a Option<String>,
            description: &'a str,
            arguments: &'a [GraphqlSemanticArgumentDescriptor],
            result_type: &'a GraphqlSemanticTypeRef,
            result_disclosure: &'a Option<GraphqlSemanticResultDisclosure>,
            is_exposed: bool,
            has_authorization_policy: bool,
            ai_mutation_execution: Option<AiMutationExecutionPolicy>,
            subscription_observation: &'a Option<GraphqlSubscriptionObservationDescriptor>,
        }

        #[derive(Serialize)]
        struct PrePrFingerprintInput<'a> {
            algorithm: &'static str,
            version: u16,
            entities: &'a [GraphqlEntitySemanticMetadata],
            operations: Vec<PrePrOperationFingerprintInput<'a>>,
        }

        let base = catalog_with_unique_type_refs(32);
        let entities = base.entities;
        let query_op = GraphqlSemanticOperationDescriptor::generated(
            GraphqlOperationKind::Query,
            GeneratedGraphqlOperationCategory::SingleRead,
            "E000",
            "e000",
            "Fetch one E000.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "id".into(),
                description: "Identifier.".into(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ID",
                    GraphqlSemanticTypeKind::Scalar,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("E000", GraphqlSemanticTypeKind::Object, true),
            true,
        )
        .unwrap();
        let mutation_op = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Mutation,
            "archiveE000",
            "Archive an E000 record.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "id".into(),
                description: "Identifier.".into(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ID",
                    GraphqlSemanticTypeKind::Scalar,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Boolean", GraphqlSemanticTypeKind::Scalar, false),
            true,
        )
        .unwrap()
        .with_ai_mutation_execution(AiMutationExecutionPolicy::ApprovalRequired)
        .unwrap();
        let subscription_op = GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Subscription,
            "e000Changed",
            "Observe E000 changes.",
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "id".into(),
                description: "Identifier.".into(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "ID",
                    GraphqlSemanticTypeKind::Scalar,
                    true,
                ),
            }],
            GraphqlSemanticTypeRef::named("E000", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .unwrap()
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::BestEffort,
            maximum_duration_seconds: Some(60),
            maximum_events: Some(100),
            condition_fields: vec![GraphqlSubscriptionConditionField {
                field_name: "f0".into(),
                operators: vec![GraphqlSubscriptionConditionOperator::Equal],
            }],
        })
        .unwrap();

        let catalog = GraphqlSemanticCatalog::compose_descriptors(
            entities,
            vec![query_op, mutation_op, subscription_op],
        )
        .unwrap();
        assert_eq!(catalog.operations.len(), 3);

        let reference = PrePrFingerprintInput {
            algorithm: GRAPHQL_SEMANTIC_FINGERPRINT_ALGORITHM,
            version: catalog.version,
            entities: &catalog.entities,
            operations: catalog
                .operations
                .iter()
                .map(|operation| PrePrOperationFingerprintInput {
                    kind: operation.kind,
                    field_name: &operation.field_name,
                    source: operation.source,
                    generated_category: operation.generated_category,
                    generated_entity_name: &operation.generated_entity_name,
                    description: &operation.description,
                    arguments: &operation.arguments,
                    result_type: &operation.result_type,
                    result_disclosure: &operation.result_disclosure,
                    is_exposed: operation.is_exposed,
                    has_authorization_policy: operation.has_authorization_policy,
                    ai_mutation_execution: operation.ai_mutation_execution,
                    subscription_observation: &operation.subscription_observation,
                })
                .collect(),
        };
        let reference_value = serde_json::to_value(reference).unwrap();
        let expected = hex_sha256(&canonical_json_bytes(&reference_value));
        assert_eq!(catalog.fingerprint, expected);
    }

    /// #207: exact matching stays off the wire and out of the fingerprint, so
    /// existing catalogues are byte-identical; `host_custom` is recorded,
    /// fingerprinted, survives both extension encodings, and cannot be
    /// silently dropped.
    #[test]
    fn scope_matching_is_exact_by_default_and_host_custom_is_bound() {
        let exact = GraphqlSemanticCatalog::compose_descriptors(
            catalog_with_unique_type_refs(4).entities,
            [],
        )
        .unwrap();
        assert_eq!(exact.scope_matching, GraphqlScopeMatchingMode::Exact);
        let exact_json = serde_json::to_value(&exact).unwrap();
        assert!(exact_json.get("scope_matching").is_none());
        // A legacy document has no field and decodes as exact.
        let legacy: GraphqlSemanticCatalog = serde_json::from_value(exact_json.clone()).unwrap();
        assert_eq!(legacy, exact);
        legacy.validate().unwrap();

        let host = exact
            .clone()
            .with_scope_matching(GraphqlScopeMatchingMode::HostCustom)
            .unwrap();
        assert_ne!(host.fingerprint, exact.fingerprint);
        let host_json = serde_json::to_value(&host).unwrap();
        assert_eq!(
            host_json["scope_matching"],
            serde_json::json!("host_custom")
        );
        // The streamed fingerprint is the canonical JSON hash with the key.
        let reference = serde_json::json!({
            "algorithm": GRAPHQL_SEMANTIC_FINGERPRINT_ALGORITHM,
            "entities": host_json["entities"],
            "operations": [],
            "scope_matching": "host_custom",
            "version": host.version,
        });
        assert_eq!(
            host.fingerprint,
            hex_sha256(&canonical_json_bytes(&reference))
        );
        for payload in [
            host.extension_payload().unwrap(),
            host.compact_extension_payload().unwrap(),
        ] {
            let decoded = GraphqlSemanticCatalog::from_extension_payload(payload).unwrap();
            assert_eq!(decoded, host);
            assert_eq!(decoded.scope_matching, GraphqlScopeMatchingMode::HostCustom);
        }
        // Dropping the declaration leaves a stale fingerprint: refused.
        let mut downgraded = host_json.clone();
        downgraded.as_object_mut().unwrap().remove("scope_matching");
        assert!(GraphqlSemanticCatalog::from_extension_payload(downgraded).is_err());
        let mut compact = host.compact_extension_payload().unwrap();
        compact.as_object_mut().unwrap().remove("scope_matching");
        assert!(GraphqlSemanticCatalog::from_extension_payload(compact).is_err());
        // An unknown mode is refused rather than read as exact.
        let mut unknown = host_json;
        unknown["scope_matching"] = serde_json::json!("prefix");
        assert!(GraphqlSemanticCatalog::from_extension_payload(unknown).is_err());

        let restored = host
            .with_scope_matching(GraphqlScopeMatchingMode::Exact)
            .unwrap();
        assert_eq!(restored, exact);
    }
}
