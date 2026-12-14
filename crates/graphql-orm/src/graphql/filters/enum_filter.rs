//! Filter input of `#[graphql_orm(enum_text)]` fields.

use super::{StringFilter, semantic_filter_contract, semantic_filter_scalar};
use crate::graphql::input_object;
use crate::graphql::orm::{
    __enum_text_name, GraphqlSemanticFilterInputMetadata, GraphqlSemanticFilterOperator,
    GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use async_graphql::registry::Registry;
use async_graphql::resolver_utils::EnumType;
use async_graphql::{InputObjectType, InputType, InputValueResult, Value};
use std::borrow::Cow;

/// Filter for a closed enum stored as its GraphQL names
/// (`#[graphql_orm(enum_text)]`).
///
/// The GraphQL input type is `<EnumName>EnumFilter`. Every entity field with the
/// same enum shares it.
///
/// `eq` and `ne` compare with one enum value. `in_list` matches any of its
/// values, and an empty list matches no rows. `not_in` matches none of its
/// values, and an empty list adds no predicate. `is_null` selects `NULL` when
/// `true` and `NOT NULL` when `false`. A comparison never matches a `NULL`
/// column. There are no ordering or pattern operators.
pub struct EnumFilter<T> {
    /// The column equals this value.
    pub eq: Option<T>,
    /// The column is not `NULL` and differs from this value.
    pub ne: Option<T>,
    /// The column equals one of these values.
    pub in_list: Option<Vec<T>>,
    /// The column is not `NULL` and equals none of these values.
    pub not_in: Option<Vec<T>>,
    /// `true` selects `NULL`, `false` selects `NOT NULL`.
    pub is_null: Option<bool>,
}

impl<T> Default for EnumFilter<T> {
    fn default() -> Self {
        Self {
            eq: None,
            ne: None,
            in_list: None,
            not_in: None,
            is_null: None,
        }
    }
}

impl<T: EnumType> Clone for EnumFilter<T> {
    fn clone(&self) -> Self {
        Self {
            eq: self.eq,
            ne: self.ne,
            in_list: self.in_list.clone(),
            not_in: self.not_in.clone(),
            is_null: self.is_null,
        }
    }
}

// Shows the GraphQL names. This type needs no `Debug` on the host enum, but the
// generated create and update inputs derive it and do.
impl<T: EnumType> std::fmt::Debug for EnumFilter<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EnumFilter")
            .field("eq", &self.eq.map(__enum_text_name))
            .field("ne", &self.ne.map(__enum_text_name))
            .field("in_list", &names(self.in_list.as_deref()))
            .field("not_in", &names(self.not_in.as_deref()))
            .field("is_null", &self.is_null)
            .finish()
    }
}

fn names<T: EnumType>(values: Option<&[T]>) -> Option<Vec<&'static str>> {
    values.map(|values| values.iter().copied().map(__enum_text_name).collect())
}

/// `eq`, `ne`, `in_list`, `not_in` and `is_null` under the selected field case,
/// as the static filters spell them.
const FIELD_NAMES: [&str; 5] = if cfg!(graphql_orm_field_case = "pascal") {
    ["Eq", "Ne", "InList", "NotIn", "IsNull"]
} else if cfg!(graphql_orm_field_case = "snake") {
    ["eq", "ne", "in_list", "not_in", "is_null"]
} else if cfg!(graphql_orm_field_case = "screaming_snake") {
    ["EQ", "NE", "IN_LIST", "NOT_IN", "IS_NULL"]
} else if cfg!(graphql_orm_field_case = "lower") {
    ["eq", "ne", "inlist", "notin", "isnull"]
} else if cfg!(graphql_orm_field_case = "upper") {
    ["EQ", "NE", "INLIST", "NOTIN", "ISNULL"]
} else {
    ["eq", "ne", "inList", "notIn", "isNull"]
};

const fn input_field<V: InputType>(name: &'static str) -> input_object::InputField {
    input_object::InputField {
        name,
        description: None,
        type_info: V::create_type_info,
        federation_fields: V::federation_fields,
    }
}

impl<T: EnumType + InputType> input_object::GeneratedInputFields for EnumFilter<T> {
    const FIELDS: &'static [input_object::InputField] = &[
        input_field::<Option<T>>(FIELD_NAMES[0]),
        input_field::<Option<T>>(FIELD_NAMES[1]),
        input_field::<Option<Vec<T>>>(FIELD_NAMES[2]),
        input_field::<Option<Vec<T>>>(FIELD_NAMES[3]),
        input_field::<Option<bool>>(FIELD_NAMES[4]),
    ];
}

impl<T: EnumType + InputType> InputType for EnumFilter<T> {
    type RawValueType = Self;

    fn type_name() -> Cow<'static, str> {
        Cow::Owned(format!("{}EnumFilter", <T as InputType>::type_name()))
    }

    fn create_type_info(registry: &mut Registry) -> String {
        input_object::create_type_info::<Self>(
            registry,
            &<Self as InputType>::type_name(),
            None,
            <Self as input_object::GeneratedInputFields>::FIELDS,
        )
    }

    fn parse(value: Option<Value>) -> InputValueResult<Self> {
        let object = input_object::expect_object::<Self>(value)?;
        Ok(Self {
            eq: input_object::parse_field(&object, FIELD_NAMES[0])?,
            ne: input_object::parse_field(&object, FIELD_NAMES[1])?,
            in_list: input_object::parse_field(&object, FIELD_NAMES[2])?,
            not_in: input_object::parse_field(&object, FIELD_NAMES[3])?,
            is_null: input_object::parse_field(&object, FIELD_NAMES[4])?,
        })
    }

    fn to_value(&self) -> Value {
        input_object::to_value(&[
            (FIELD_NAMES[0], &self.eq),
            (FIELD_NAMES[1], &self.ne),
            (FIELD_NAMES[2], &self.in_list),
            (FIELD_NAMES[3], &self.not_in),
            (FIELD_NAMES[4], &self.is_null),
        ])
    }

    fn federation_fields() -> Option<String> {
        input_object::federation_fields(<Self as input_object::GeneratedInputFields>::FIELDS)
    }

    fn as_raw_value(&self) -> Option<&Self::RawValueType> {
        Some(self)
    }
}

impl<T: EnumType + InputType> InputObjectType for EnumFilter<T> {}

impl<T: EnumType> EnumFilter<T> {
    /// Bound the lists before SQL is generated; applies to GraphQL input and to
    /// filters built in Rust.
    ///
    /// # Errors
    ///
    /// `INVALID_INPUT` when `in_list` or `not_in` holds more than
    /// [`MAX_FILTER_LIST_OPERANDS`](super::MAX_FILTER_LIST_OPERANDS) operands.
    pub fn validate(&self) -> crate::Result<()> {
        super::validate_filter_lists(self.in_list.as_ref(), self.not_in.as_ref())
    }

    /// The same predicate over the stored GraphQL names.
    #[doc(hidden)]
    #[must_use]
    pub fn __text_filter(&self) -> StringFilter {
        let owned = |values: Option<&[T]>| {
            names(values).map(|names| names.into_iter().map(str::to_owned).collect())
        };
        StringFilter {
            eq: self.eq.map(|value| __enum_text_name(value).to_owned()),
            ne: self.ne.map(|value| __enum_text_name(value).to_owned()),
            in_list: owned(self.in_list.as_deref()),
            not_in: owned(self.not_in.as_deref()),
            is_null: self.is_null,
            ..StringFilter::default()
        }
    }

    /// Evaluate the filter on a loaded row: `None` is SQL `UNKNOWN`.
    #[doc(hidden)]
    #[must_use]
    pub fn __matches(&self, value: Option<T>) -> Option<bool> {
        if self.in_list.as_ref().is_some_and(Vec::is_empty)
            || self
                .is_null
                .is_some_and(|is_null| value.is_none() != is_null)
        {
            return Some(false);
        }
        let Some(value) = value else {
            let compares = self.eq.is_some()
                || self.ne.is_some()
                || self.in_list.is_some()
                || self.not_in.as_ref().is_some_and(|list| !list.is_empty());
            return (!compares).then_some(true);
        };
        Some(
            self.eq.is_none_or(|expected| value == expected)
                && self.ne.is_none_or(|expected| value != expected)
                && self
                    .in_list
                    .as_ref()
                    .is_none_or(|list| list.contains(&value))
                && self
                    .not_in
                    .as_ref()
                    .is_none_or(|list| !list.contains(&value)),
        )
    }
}

impl<T: EnumType + InputType> EnumFilter<T> {
    /// Declares this implementation's exact canonical operator input contract.
    ///
    /// Generated metadata uses this declaration; it grants no resolver authority.
    pub fn graphql_semantic_filter_input() -> GraphqlSemanticFilterInputMetadata {
        use GraphqlSemanticFilterOperator::{Equal, In, IsNull, NotEqual, NotIn};
        let value = |nullable| {
            GraphqlSemanticTypeRef::named(
                <T as InputType>::type_name().into_owned(),
                GraphqlSemanticTypeKind::Enum,
                nullable,
            )
        };
        semantic_filter_contract::<Self>(
            value(false),
            vec![
                (Equal, "eq", value(true)),
                (NotEqual, "ne", value(true)),
                (
                    In,
                    "in_list",
                    GraphqlSemanticTypeRef::list(true, None, value(false)),
                ),
                (
                    NotIn,
                    "not_in",
                    GraphqlSemanticTypeRef::list(true, None, value(false)),
                ),
                (IsNull, "is_null", semantic_filter_scalar("Boolean", true)),
            ],
            vec![],
            true,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphql::filters::{MAX_FILTER_LIST_OPERANDS, UuidFilter};
    use async_graphql::registry::MetaType;

    #[derive(async_graphql::Enum, Clone, Copy, PartialEq, Eq)]
    #[graphql(name = "ReviewStage", rename_items = "camelCase")]
    enum Stage {
        InReview,
        #[graphql(name = "SIGNED_OFF")]
        Done,
    }

    fn input_fields(registry: &Registry, name: &str) -> Vec<(String, String)> {
        let Some(MetaType::InputObject { input_fields, .. }) = registry.types.get(name) else {
            panic!("{name} is not a registered input object");
        };
        input_fields
            .values()
            .map(|field| (field.name.clone(), field.ty.clone()))
            .collect()
    }

    #[test]
    fn input_type_has_the_uuid_filter_operators_over_the_enum() {
        let mut registry = Registry::default();
        EnumFilter::<Stage>::create_type_info(&mut registry);
        UuidFilter::create_type_info(&mut registry);
        assert_eq!(EnumFilter::<Stage>::type_name(), "ReviewStageEnumFilter");
        let expected = input_fields(&registry, &UuidFilter::type_name())
            .into_iter()
            .map(|(name, ty)| (name, ty.replace("UUID", "ReviewStage")))
            .collect::<Vec<_>>();
        assert_eq!(input_fields(&registry, "ReviewStageEnumFilter"), expected);
    }

    #[test]
    fn input_round_trips_and_refuses_unknown_names() {
        let filter = EnumFilter {
            eq: Some(Stage::Done),
            not_in: Some(vec![Stage::InReview]),
            is_null: Some(false),
            ..EnumFilter::default()
        };
        let value = filter.to_value();
        let Ok(parsed) = EnumFilter::<Stage>::parse(Some(value.clone())) else {
            panic!("a filter parses its own value");
        };
        assert_eq!(parsed.to_value(), value);
        assert_eq!(format!("{parsed:?}"), format!("{filter:?}"));
        assert!(format!("{parsed:?}").contains("SIGNED_OFF"));

        let mut object = async_graphql::indexmap::IndexMap::new();
        object.insert(
            async_graphql::Name::new(FIELD_NAMES[0]),
            Value::Enum(async_graphql::Name::new("Done")),
        );
        assert!(EnumFilter::<Stage>::parse(Some(Value::Object(object))).is_err());
    }

    #[test]
    fn semantic_contract_names_the_enum_operand() {
        let contract = EnumFilter::<Stage>::graphql_semantic_filter_input();
        let json = serde_json::to_string(&contract).expect("serializable contract");
        assert!(json.contains("ReviewStageEnumFilter"), "{json}");
        assert!(!json.contains("\"String\""), "{json}");
    }

    #[test]
    fn rows_match_with_three_valued_null_semantics() {
        let all = EnumFilter::<Stage>::default();
        assert_eq!(all.__matches(None), Some(true));
        assert_eq!(all.__matches(Some(Stage::Done)), Some(true));

        let eq = EnumFilter {
            eq: Some(Stage::Done),
            ..EnumFilter::default()
        };
        assert_eq!(eq.__matches(Some(Stage::Done)), Some(true));
        assert_eq!(eq.__matches(Some(Stage::InReview)), Some(false));
        assert_eq!(eq.__matches(None), None);

        let ne = EnumFilter {
            ne: Some(Stage::Done),
            ..EnumFilter::default()
        };
        assert_eq!(ne.__matches(Some(Stage::InReview)), Some(true));
        assert_eq!(ne.__matches(None), None);

        let nothing = EnumFilter::<Stage> {
            in_list: Some(vec![]),
            ..EnumFilter::default()
        };
        assert_eq!(nothing.__matches(None), Some(false));
        let anything = EnumFilter::<Stage> {
            not_in: Some(vec![]),
            ..EnumFilter::default()
        };
        assert_eq!(anything.__matches(None), Some(true));
        let null = EnumFilter::<Stage> {
            is_null: Some(true),
            ..EnumFilter::default()
        };
        assert_eq!(null.__matches(None), Some(true));
        assert_eq!(null.__matches(Some(Stage::Done)), Some(false));
    }

    #[test]
    fn lists_are_bounded() {
        let filter = |length| EnumFilter {
            in_list: Some(vec![Stage::Done; length]),
            ..EnumFilter::default()
        };
        assert!(filter(MAX_FILTER_LIST_OPERANDS).validate().is_ok());
        assert!(filter(MAX_FILTER_LIST_OPERANDS + 1).validate().is_err());
    }
}
