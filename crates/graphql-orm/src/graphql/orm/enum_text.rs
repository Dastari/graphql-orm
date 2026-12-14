//! Storage of `#[graphql_orm(enum_text)]` fields: an async-graphql enum as its
//! GraphQL value names in a text column.

use async_graphql::resolver_utils::EnumType;

/// The stored text of `value`: its GraphQL name, after `#[graphql(name)]` and
/// `rename_items`.
#[doc(hidden)]
#[must_use]
pub fn __enum_text_name<T: EnumType>(value: T) -> &'static str {
    T::items()
        .iter()
        .find(|item| item.value == value)
        // `#[derive(Enum)]` lists every variant, and async-graphql itself
        // cannot output a value that a manual implementation leaves out.
        .expect("a GraphQL enum lists every value")
        .name
}

/// The stored text is no value of the field's enum. The text itself is not kept:
/// it is row data, and this error reaches logs and callers.
#[derive(Debug)]
struct UnknownEnumText {
    entity: &'static str,
    field: &'static str,
    graphql_enum: String,
}

impl std::fmt::Display for UnknownEnumText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "entity `{}` field `{}`: the stored text is not a value of the GraphQL enum `{}`",
            self.entity, self.field, self.graphql_enum
        )
    }
}

impl std::error::Error for UnknownEnumText {}

/// Decode a nullable `enum_text` column. The match is exact: case and
/// surrounding spaces are significant.
#[doc(hidden)]
pub fn __enum_text_optional<T: EnumType + async_graphql::OutputType>(
    stored: Option<String>,
    column: &str,
    entity: &'static str,
    field: &'static str,
) -> crate::Result<Option<T>> {
    let Some(stored) = stored else {
        return Ok(None);
    };
    T::items()
        .iter()
        .find(|item| item.name == stored)
        .map(|item| Some(item.value))
        .ok_or_else(|| sqlx::Error::ColumnDecode {
            index: column.to_owned(),
            source: Box::new(UnknownEnumText {
                entity,
                field,
                graphql_enum: <T as async_graphql::OutputType>::type_name().into_owned(),
            }),
        })
}

/// [`parse_graphql_type`](super::parse_graphql_type) of a type whose name is
/// known to be an enum. A rendered type does not say so, and the parser reads
/// every name it does not know as an object.
///
/// # Errors
///
/// As `parse_graphql_type`.
#[doc(hidden)]
pub fn __parse_graphql_enum_type(
    rendered: &str,
) -> Result<super::GraphqlSemanticTypeRef, super::GraphqlSemanticError> {
    let mut parsed = super::parse_graphql_type(rendered)?;
    let mut current = &mut parsed;
    loop {
        match current {
            super::GraphqlSemanticTypeRef::Named { kind, .. } => {
                *kind = super::GraphqlSemanticTypeKind::Enum;
                return Ok(parsed);
            }
            super::GraphqlSemanticTypeRef::List { item, .. } => current = item,
        }
    }
}

/// Refuse text that is no value of the enum, for results that carry the stored
/// text itself, such as aggregate group keys.
#[doc(hidden)]
pub fn __enum_text_check<T: EnumType + async_graphql::OutputType>(
    stored: &str,
    column: &str,
    entity: &'static str,
    field: &'static str,
) -> crate::Result<()> {
    __enum_text_optional::<T>(Some(stored.to_owned()), column, entity, field).map(|_| ())
}

/// Decode a required `enum_text` column.
#[doc(hidden)]
pub fn __enum_text_required<T: EnumType + async_graphql::OutputType>(
    stored: Option<String>,
    column: &str,
    entity: &'static str,
    field: &'static str,
) -> crate::Result<T> {
    __enum_text_optional(stored, column, entity, field)?.ok_or_else(|| sqlx::Error::ColumnDecode {
        index: column.to_owned(),
        source: Box::new(sqlx::error::UnexpectedNullError),
    })
}

/// Append an `enum_text` filter through the text renderers, so clause shape and
/// bind order are those of a string field.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub fn __gom_render_enum_text_filter<T: EnumType>(
    filter: &crate::graphql::filters::EnumFilter<T>,
    backend: super::DatabaseBackend,
    column: &str,
    bin2_column: bool,
    conditions: &mut Vec<String>,
    values: &mut Vec<super::SqlValue>,
) {
    let filter = filter.__text_filter();
    if backend != super::DatabaseBackend::Mssql {
        super::__gom_render_string_filter(&filter, backend, column, "", conditions, values);
    } else if bin2_column {
        super::__gom_render_bin2_mssql_string_filter(&filter, backend, column, conditions, values);
    } else {
        super::__gom_render_exact_mssql_string_filter(&filter, backend, column, conditions, values);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(async_graphql::Enum, Clone, Copy, Debug, PartialEq, Eq)]
    #[graphql(rename_items = "snake_case")]
    enum Stage {
        InReview,
        #[graphql(name = "SIGNED_OFF")]
        Done,
    }

    fn decode(stored: Option<&str>) -> crate::Result<Option<Stage>> {
        __enum_text_optional(stored.map(str::to_owned), "stage_code", "Ticket", "stage")
    }

    #[test]
    fn names_follow_the_graphql_rename_rules() {
        assert_eq!(__enum_text_name(Stage::InReview), "in_review");
        assert_eq!(__enum_text_name(Stage::Done), "SIGNED_OFF");
        assert_eq!(decode(Some("in_review")).unwrap(), Some(Stage::InReview));
        assert_eq!(decode(Some("SIGNED_OFF")).unwrap(), Some(Stage::Done));
        assert_eq!(decode(None).unwrap(), None);
    }

    #[test]
    fn unknown_text_names_entity_field_and_enum_but_not_the_value() {
        for stored in [
            "InReview",
            "signed_off",
            "SIGNED_OFF ",
            "",
            "\"SIGNED_OFF\"",
        ] {
            let error = decode(Some(stored)).unwrap_err();
            assert!(
                matches!(&error, sqlx::Error::ColumnDecode { index, .. } if index == "stage_code")
            );
            let text = error.to_string();
            assert!(
                text.contains(
                    "entity `Ticket` field `stage`: the stored text is not a value of the GraphQL enum `Stage`"
                ),
                "{text}"
            );
        }
        let error = decode(Some("private-marker")).unwrap_err();
        assert!(!format!("{error} {error:?}").contains("private-marker"));
    }

    #[test]
    fn required_column_refuses_null() {
        let error =
            __enum_text_required::<Stage>(None, "stage_code", "Ticket", "stage").unwrap_err();
        assert!(error.to_string().contains("stage_code"), "{error}");
    }
}
