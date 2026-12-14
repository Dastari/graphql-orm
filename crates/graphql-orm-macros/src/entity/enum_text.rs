//! `#[graphql_orm(enum_text)]`: an async-graphql enum stored as its value names.

use super::metadata::{FieldMetadata, ParsedField};
use super::sql_types::{option_inner_type, type_path_last_ident};
use crate::backend::BackendKind;
use quote::quote;
use syn::spanned::Spanned;

/// A bounded Unicode column with a binary collation: indexable, and equal only
/// for identical text. GraphQL names are ASCII and need no more.
const MSSQL_ENUM_TEXT: &str = "NVARCHAR(128) COLLATE Latin1_General_100_BIN2";
const MSSQL_ENUM_TEXT_COLLATION: &str = "Latin1_General_100_BIN2";

/// Rust types the generators map by name, so an enum cannot be behind them.
const BUILT_IN_TYPES: &[&str] = &[
    "String",
    "str",
    "char",
    "bool",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "f32",
    "f64",
    "Uuid",
    "Decimal",
    "Vec",
    "Option",
    "NaiveDate",
    "NaiveDateTime",
    "NaiveTime",
    "DateTime",
    "OffsetDateTime",
];

/// The enum behind `E` or `Option<E>`.
pub(super) fn enum_type(field_type: &syn::Type) -> &syn::Type {
    option_inner_type(field_type).unwrap_or(field_type)
}

pub(super) fn filter_type(field_type: &syn::Type) -> proc_macro2::TokenStream {
    let ty = enum_type(field_type);
    quote! { ::graphql_orm::graphql::filters::EnumFilter::<#ty> }
}

/// Requires the field type to be an async-graphql enum. The function name is
/// part of the compiler's error, which points at the field type.
pub(super) fn type_witness(field_type: &syn::Type) -> proc_macro2::TokenStream {
    let ty = enum_type(field_type);
    quote::quote_spanned! {ty.span()=>
        const _: fn() = {
            fn enum_text_requires_an_async_graphql_enum<
                T: ::graphql_orm::async_graphql::resolver_utils::EnumType,
            >() {}
            enum_text_requires_an_async_graphql_enum::<#ty>
        };
    }
}

/// Refuse every option that gives the field another storage form, or that
/// would silently treat the enum as something else.
pub(super) fn validate(
    field: &syn::Field,
    meta: &FieldMetadata,
    filterable_type_declared: bool,
) -> syn::Result<()> {
    let refuse = |message: String| Err(syn::Error::new_spanned(field, message));
    let ty = enum_type(&field.ty);
    match type_path_last_ident(ty) {
        Some(name) if !BUILT_IN_TYPES.iter().any(|built_in| name == built_in) => {}
        _ => {
            return refuse(
                "enum_text requires a field whose type is an async-graphql Enum or Option of one"
                    .to_owned(),
            );
        }
    }

    let storage = "it already decides how the field is stored";
    let key = "generated keys support String, UUID, integer, float and boolean columns only";
    let order = "an enum has no order that the database shares";
    let closed = "the enum already closes the set of values";
    let search = "search reads String fields";
    let conflicts: &[(bool, &str, &str)] = &[
        (meta.is_json_field, "json", storage),
        (meta.spatial.is_some(), "spatial", storage),
        (meta.is_date_field, "date_field", storage),
        (meta.is_boolean_field, "boolean_field", storage),
        (meta.decimal.is_some(), "decimal", storage),
        (meta.mssql_money, "mssql_money", storage),
        (meta.time_offset_datetime, "time_offset_datetime", storage),
        (meta.is_relation, "relation", "a relation has no column"),
        (meta.skip_db, "skip_db", "the field has no column"),
        (
            meta.transform_read.is_some(),
            "transform(read = ...)",
            "the column holds the enum value name, which is decoded as stored",
        ),
        (
            meta.sort_normalizer.is_some(),
            "sort_normalizer",
            "it normalizes String fields, and enum_text sorts by the stored name",
        ),
        (meta.is_primary_key, "primary_key", key),
        (meta.is_version, "version", "a record version is an integer"),
        (
            meta.host_managed_timestamp,
            "timestamp",
            "the column does not hold a time",
        ),
        (
            meta.subscription_filterable,
            "subscription_filterable",
            "subscription filters support string, uuid, boolean, integer and decimal fields",
        ),
        (meta.search.is_some(), "searchable", search),
        (!meta.search_json.is_empty(), "search_json", search),
        (meta.search_relation.is_some(), "search_relation", search),
        (meta.gte_field.is_some(), "gte_field", order),
        (meta.gt_field.is_some(), "gt_field", order),
        (meta.lte_field.is_some(), "lte_field", order),
        (meta.lt_field.is_some(), "lt_field", order),
        (meta.minimum.is_some(), "minimum", closed),
        (meta.maximum.is_some(), "maximum", closed),
        (
            meta.exclusive_minimum.is_some(),
            "exclusive_minimum",
            closed,
        ),
        (
            meta.exclusive_maximum.is_some(),
            "exclusive_maximum",
            closed,
        ),
        (meta.non_negative, "non_negative", closed),
        (meta.min_length.is_some(), "min_length", closed),
        (meta.max_length.is_some(), "max_length", closed),
        (!meta.one_of.is_empty(), "one_of", closed),
        (
            meta.backup_policy.as_deref() == Some("redact"),
            "backup(redact)",
            "a restored placeholder is not a value of the enum; use backup(exclude)",
        ),
    ];
    if let Some((_, option, reason)) = conflicts.iter().find(|(declared, ..)| *declared) {
        return refuse(format!(
            "enum_text cannot be combined with {option}: {reason}"
        ));
    }

    if filterable_type_declared && meta.filterable.as_deref() != Some("enum") {
        return refuse(
            "an enum_text field has an enum filter: use #[filterable] or #[filterable(type = \"enum\")]"
                .to_owned(),
        );
    }
    // CHAR pads, so a value would not decode; TEXT and NTEXT cannot be compared.
    if let Some(sql_type) = &meta.mssql_type
        && !matches!(sql_type.split('(').next(), Some("VARCHAR" | "NVARCHAR"))
    {
        return refuse(
            "enum_text with mssql_type requires VARCHAR(n|MAX) or NVARCHAR(n|MAX)".to_owned(),
        );
    }
    let rust_name = field.ident.as_ref().map(ToString::to_string);
    if [rust_name.as_deref(), meta.db_column.as_deref()]
        .into_iter()
        .flatten()
        .any(|name| {
            name.eq_ignore_ascii_case("created_at") || name.eq_ignore_ascii_case("updated_at")
        })
    {
        return refuse(
            "enum_text cannot be used for created_at or updated_at: generated writes store a time there"
                .to_owned(),
        );
    }
    Ok(())
}

/// Entity declarations that name an `enum_text` field in a role it cannot have.
pub(super) fn validate_entity(parsed_fields: &[ParsedField]) -> syn::Result<()> {
    let enum_field = |name: &str| {
        parsed_fields.iter().find(|parsed| {
            parsed.meta.enum_text
                && parsed
                    .field
                    .ident
                    .as_ref()
                    .is_some_and(|ident| ident == name)
        })
    };
    if let Some(parsed) = enum_field("id")
        && !parsed_fields.iter().any(|other| other.meta.is_primary_key)
    {
        return Err(syn::Error::new_spanned(
            &parsed.field,
            "enum_text cannot be used for the implicit primary key `id`: generated keys support String, UUID, integer, float and boolean columns only",
        ));
    }
    for relation in parsed_fields
        .iter()
        .filter(|parsed| parsed.meta.is_relation)
    {
        let meta = &relation.meta;
        let condition = meta.relation_source_condition.as_ref();
        if let Some(name) = meta
            .relation_from
            .iter()
            .chain(meta.relation_from_fields.iter().flatten())
            .chain(condition.map(|condition| &condition.member))
            .find(|name| enum_field(name.as_str()).is_some())
        {
            return Err(syn::Error::new_spanned(
                &relation.field,
                format!(
                    "enum_text field `{name}` cannot be a relation key or source condition: relation values must be String, UUID, integer, float or boolean"
                ),
            ));
        }
    }
    Ok(())
}

pub(super) fn sql_type(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Sqlite | BackendKind::Postgres => "TEXT",
        BackendKind::Mssql => MSSQL_ENUM_TEXT,
    }
}

/// The inserted value in SQL. The SQL Server upsert copies its values into a
/// temporary table and compares them with the stored columns, which fails when
/// the two have different collations.
pub(crate) fn insert_expr(backend: BackendKind, meta: &FieldMetadata, value: &str) -> String {
    if backend == BackendKind::Mssql && meta.mssql_type.is_none() {
        format!("{value} COLLATE {MSSQL_ENUM_TEXT_COLLATION}")
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::super::field_attrs::{collect_parsed_fields, parse_field_metadata};
    use super::super::sql_types::{rust_type_to_sql_type, scalar_text_bind_tokens};
    use super::*;

    /// The refusal of `#[graphql_orm(enum_text)] <declaration>`.
    fn refusal(declaration: &str) -> String {
        let item: syn::ItemStruct = syn::parse_str(&format!(
            "struct S {{ #[graphql_orm(enum_text)] {declaration} }}"
        ))
        .expect("test field");
        let field = item.fields.iter().next().expect("one field");
        match parse_field_metadata(field) {
            Ok(_) => panic!("`{declaration}` must be refused"),
            Err(error) => error.to_string(),
        }
    }

    fn parsed(declaration: &str) -> (syn::Field, FieldMetadata) {
        let item: syn::ItemStruct =
            syn::parse_str(&format!("struct S {{ {declaration} }}")).expect("test field");
        let field = item.fields.iter().next().expect("one field").clone();
        let meta = parse_field_metadata(&field).expect("valid field");
        (field, meta)
    }

    #[test]
    fn conflicting_options_are_refused_by_name() {
        for (attribute, option) in [
            ("#[graphql_orm(json)]", "json"),
            ("#[json_field]", "json"),
            ("#[date_field]", "date_field"),
            ("#[boolean_field]", "boolean_field"),
            (
                "#[graphql_orm(decimal(precision = 9, scale = 2))]",
                "decimal",
            ),
            ("#[graphql_orm(mssql_money)]", "mssql_money"),
            (
                "#[relation(target = \"T\", from = \"a\", to = \"b\")]",
                "relation",
            ),
            ("#[skip_db]", "skip_db"),
            ("#[transform(read = \"decrypt\")]", "transform(read = ...)"),
            (
                "#[sortable] #[graphql_orm(sort_normalizer = Normalizer)]",
                "sort_normalizer",
            ),
            ("#[primary_key]", "primary_key"),
            ("#[graphql_orm(version)]", "version"),
            ("#[graphql_orm(timestamp = \"host\")]", "timestamp"),
            (
                "#[filterable] #[subscription_filterable]",
                "subscription_filterable",
            ),
            ("#[graphql_orm(searchable(weight = \"A\"))]", "searchable"),
            ("#[graphql_orm(gte_field = \"other\")]", "gte_field"),
            ("#[graphql_orm(gt_field = \"other\")]", "gt_field"),
            ("#[graphql_orm(lte_field = \"other\")]", "lte_field"),
            ("#[graphql_orm(lt_field = \"other\")]", "lt_field"),
            ("#[graphql_orm(min_length = 1)]", "min_length"),
            ("#[graphql_orm(max_length = 9)]", "max_length"),
            ("#[graphql_orm(one_of = [\"A\"])]", "one_of"),
            ("#[backup(redact)]", "backup(redact)"),
        ] {
            let message = refusal(&format!("{attribute} stage: Stage"));
            assert!(
                message.starts_with(&format!("enum_text cannot be combined with {option}: ")),
                "{attribute}: {message}"
            );
        }
    }

    #[test]
    fn other_types_filters_and_columns_are_refused() {
        for ty in [
            "String",
            "Option<String>",
            "bool",
            "i64",
            "uuid::Uuid",
            "Vec<Stage>",
            "Option<Option<Stage>>",
            "(Stage, Stage)",
            "chrono::DateTime<chrono::Utc>",
        ] {
            assert!(
                refusal(&format!("stage: {ty}")).contains("requires a field whose type is"),
                "{ty}"
            );
        }
        for filter in ["string", "number", "date"] {
            assert!(
                refusal(&format!("#[filterable(type = \"{filter}\")] stage: Stage"))
                    .contains("an enum_text field has an enum filter"),
                "{filter}"
            );
        }
        for sql_type in ["CHAR(8)", "NCHAR(8)", "NTEXT", "INT", "DATETIME2"] {
            assert!(
                refusal(&format!(
                    "#[graphql_orm(mssql_type = \"{sql_type}\")] stage: Stage"
                ))
                .contains("requires VARCHAR(n|MAX) or NVARCHAR(n|MAX)"),
                "{sql_type}"
            );
        }
        for field in [
            "created_at: Stage",
            "#[graphql_orm(db_column = \"updated_at\")] stage: Stage",
        ] {
            assert!(
                refusal(field).contains("cannot be used for created_at or updated_at"),
                "{field}"
            );
        }
        assert!(
            refusal("#[graphql_orm(enum_text)] stage: Stage").contains("only be declared once")
        );
    }

    #[test]
    fn an_enum_filter_needs_enum_text() {
        let field: syn::ItemStruct =
            syn::parse_str("struct S { #[filterable(type = \"enum\")] stage: Stage }").unwrap();
        let error = parse_field_metadata(field.fields.iter().next().unwrap())
            .err()
            .expect("refused");
        assert!(
            error
                .to_string()
                .contains("requires #[graphql_orm(enum_text)]")
        );
    }

    #[test]
    fn filters_storage_and_binds_follow_the_option() {
        for declaration in [
            "#[filterable] #[graphql_orm(enum_text)] stage: Stage",
            "#[graphql_orm(enum_text)] #[filterable(type = \"enum\")] stage: Option<Stage>",
        ] {
            let (field, meta) = parsed(declaration);
            assert_eq!(meta.filterable.as_deref(), Some("enum"));
            for (backend, sql_type) in [
                (BackendKind::Sqlite, "TEXT"),
                (BackendKind::Postgres, "TEXT"),
                (BackendKind::Mssql, MSSQL_ENUM_TEXT),
            ] {
                assert_eq!(rust_type_to_sql_type(backend, &field.ty, &meta), sql_type);
            }
            let bind = scalar_text_bind_tokens(&field.ty, &meta, quote! { value }).to_string();
            assert!(bind.contains("__enum_text_name"), "{bind}");
            assert_eq!(
                filter_type(&field.ty).to_string(),
                quote! { ::graphql_orm::graphql::filters::EnumFilter::<Stage> }.to_string()
            );
        }
        let (field, meta) =
            parsed("#[graphql_orm(enum_text, mssql_type = \"VARCHAR(20)\")] stage: Stage");
        assert_eq!(
            rust_type_to_sql_type(BackendKind::Mssql, &field.ty, &meta),
            "VARCHAR(20)"
        );
        assert_eq!(insert_expr(BackendKind::Mssql, &meta, "?"), "?");
    }

    #[test]
    fn keys_and_relation_members_are_refused() {
        let refusal = |source: &str| {
            let item: syn::ItemStruct = syn::parse_str(source).expect("test struct");
            let parsed = collect_parsed_fields(item.fields.iter()).expect("valid fields");
            validate_entity(&parsed)
                .err()
                .map(|error| error.to_string())
        };
        assert!(
            refusal("struct S { #[graphql_orm(enum_text)] id: Stage }")
                .is_some_and(|message| message.contains("implicit primary key `id`"))
        );
        assert_eq!(
            refusal("struct S { #[primary_key] key: String, #[graphql_orm(enum_text)] id: Stage }"),
            None
        );
        for relation in [
            "target = \"T\", from = \"stage\", to = \"stage\"",
            "target = \"T\", from = [\"id\", \"stage\"], to = [\"id\", \"stage\"]",
            "target = \"T\", from = \"id\", to = \"id\", emit_fk = false, source_condition(field = \"stage\", equals = \"OPEN\")",
        ] {
            let message = refusal(&format!(
                "struct S {{ id: String, #[graphql_orm(enum_text)] stage: Stage, #[relation({relation})] other: Option<T> }}"
            ));
            assert!(
                message.as_deref().is_some_and(|message| message.contains(
                    "enum_text field `stage` cannot be a relation key or source condition"
                )),
                "{relation}: {message:?}"
            );
        }
    }
}
