use super::metadata::{EntityMetadata, FieldMetadata, ParsedField};
use crate::backend::BackendKind;
use quote::quote;

pub(crate) fn decimal_definition_tokens(meta: &FieldMetadata) -> proc_macro2::TokenStream {
    if meta.mssql_money {
        quote! { ::graphql_orm::graphql::orm::DecimalDef::mssql_money() }
    } else {
        // The caller emits a decimal definition only when the metadata is present.
        let (precision, scale) = meta.decimal.expect("validated decimal metadata");
        quote! { ::graphql_orm::graphql::orm::DecimalDef::macro_validated(#precision, #scale) }
    }
}

/// Chrono temporal types accepted by the generated bind and row paths.
pub(crate) fn chrono_temporal_type(ty: &syn::Type) -> Option<&'static str> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    let segment = path.path.segments.last()?;
    match segment.ident.to_string().as_str() {
        "NaiveDate" => Some("DATE"),
        "NaiveDateTime" => Some("DATETIME2"),
        "DateTime" => {
            let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
                return None;
            };
            let Some(syn::GenericArgument::Type(zone)) = args.args.first() else {
                return None;
            };
            match type_path_last_ident(zone)?.to_string().as_str() {
                "Utc" => Some("DATETIME2"),
                "FixedOffset" => Some("DATETIMEOFFSET"),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Bind the fallback scalar case using the type or explicit temporal field metadata.
pub(crate) fn scalar_text_bind_tokens(
    ty: &syn::Type,
    meta: &FieldMetadata,
    value: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let inner = option_inner_type(ty).unwrap_or(ty);
    if meta.enum_text {
        return quote! {
            ::graphql_orm::graphql::orm::SqlValue::String(::std::borrow::ToOwned::to_owned(
                ::graphql_orm::graphql::orm::__enum_text_name(*#value),
            ))
        };
    }
    if meta.time_offset_datetime
        || (chrono_temporal_type(inner).is_some()
            && !meta.mssql_type.as_deref().is_some_and(is_mssql_string_type))
    {
        quote! { ::graphql_orm::graphql::orm::SqlValue::from(*#value) }
    } else if is_temporal_annotation(meta) {
        quote! { ::graphql_orm::graphql::orm::SqlValue::temporal_text((#value).to_string()) }
    } else {
        quote! { ::graphql_orm::graphql::orm::SqlValue::String((#value).to_string()) }
    }
}

pub(crate) fn is_vec_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
        return segment.ident == "Vec";
    }
    false
}

pub(crate) fn is_byte_vec_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
        if segment.ident != "Vec" {
            return false;
        }

        if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
            && let Some(syn::GenericArgument::Type(syn::Type::Path(inner_path))) = args.args.first()
        {
            return inner_path
                .path
                .segments
                .last()
                .is_some_and(|inner| inner.ident == "u8");
        }
    }

    false
}

pub(crate) fn is_option_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
    {
        return segment.ident == "Option";
    }
    false
}

pub(crate) fn is_bool_type(ty: &syn::Type) -> bool {
    if type_path_last_ident(ty).is_some_and(|ident| ident == "bool") {
        return true;
    }

    option_inner_type(ty).is_some_and(is_bool_type)
}

pub(crate) fn is_string_type(ty: &syn::Type) -> bool {
    if type_path_last_ident(ty).is_some_and(|ident| ident == "String") {
        return true;
    }

    option_inner_type(ty).is_some_and(is_string_type)
}

pub(crate) fn type_path_last_ident(ty: &syn::Type) -> Option<&syn::Ident> {
    if let syn::Type::Path(type_path) = ty {
        return type_path.path.segments.last().map(|segment| &segment.ident);
    }

    None
}

pub(crate) fn option_inner_type(ty: &syn::Type) -> Option<&syn::Type> {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
        && segment.ident == "Option"
        && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
    {
        return Some(inner);
    }

    None
}

pub(crate) fn is_uuid_type(ty: &syn::Type) -> bool {
    if type_path_last_ident(ty).is_some_and(|ident| ident == "Uuid") {
        return true;
    }

    option_inner_type(ty).is_some_and(is_uuid_type)
}

fn is_serde_json_value_type(ty: &syn::Type) -> bool {
    if let syn::Type::Path(type_path) = ty {
        let segments = type_path
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect::<Vec<_>>();
        return segments.last().is_some_and(|ident| ident == "Value")
            && (segments.len() == 1
                || segments
                    .windows(2)
                    .any(|window| window[0] == "serde_json" && window[1] == "Value")
                || segments.windows(3).any(|window| {
                    window[0] == "graphql_orm" && window[1] == "serde_json" && window[2] == "Value"
                }));
    }

    false
}

pub(crate) fn is_serde_json_value_or_option(ty: &syn::Type) -> bool {
    is_serde_json_value_type(ty) || option_inner_type(ty).is_some_and(is_serde_json_value_type)
}

/// SQL Server type of a `String` column that an index must cover: a primary
/// key, a unique column, a declared index or unique member, or a foreign-key
/// source. SQL Server cannot index `NVARCHAR(MAX)`; 450 characters is the
/// 900-byte key limit of a clustered index, the default for a primary key.
pub(super) const MSSQL_INDEXABLE_STRING: &str = "NVARCHAR(450)";

/// Rust names of the persisted fields SQL Server must be able to index.
pub(super) fn mssql_indexed_fields(
    parsed_fields: &[ParsedField],
    entity_meta: &EntityMetadata,
) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for parsed in parsed_fields {
        let meta = &parsed.meta;
        let Some(ident) = parsed.field.ident.as_ref() else {
            continue;
        };
        if meta.is_primary_key || meta.unique {
            names.insert(ident.to_string());
        }
        if meta.is_relation
            && meta
                .relation_emit_foreign_key
                .unwrap_or(!meta.relation_multiple)
        {
            names.extend(meta.relation_from.iter().cloned());
            names.extend(meta.relation_from_fields.iter().flatten().cloned());
        }
    }
    for index in &entity_meta.indexes {
        names.extend(index.columns.iter().cloned());
    }
    for index in &entity_meta.conditional_indexes {
        names.extend(index.columns.iter().cloned());
    }
    // Composite unique members may name a field or its column.
    for member in entity_meta.unique_composite.iter().flatten() {
        if let Some(parsed) = parsed_fields.iter().find(|parsed| {
            parsed
                .field
                .ident
                .as_ref()
                .is_some_and(|ident| ident == member)
                || parsed.meta.db_column.as_deref() == Some(member.as_str())
        }) && let Some(ident) = parsed.field.ident.as_ref()
        {
            names.insert(ident.to_string());
        }
    }
    names
}

/// Whether `ty` is `String` or `Option<String>`.
pub(super) fn is_plain_string_type(ty: &syn::Type) -> bool {
    let ty = option_inner_type(ty).unwrap_or(ty);
    matches!(ty, syn::Type::Path(path)
        if path.path.segments.last().is_some_and(|segment| segment.ident == "String"))
}

/// Whether the field is a `String` or `Option<String>` stored as text.
pub(crate) fn is_text_column(ty: &syn::Type, meta: &FieldMetadata) -> bool {
    is_plain_string_type(ty) && !meta.is_json_field && !is_temporal_annotation(meta)
}

pub(super) fn is_temporal_annotation(meta: &FieldMetadata) -> bool {
    meta.is_date_field || meta.filterable.as_deref() == Some("date")
}

pub(super) fn native_timestamp_column(meta: &FieldMetadata) -> bool {
    meta.mssql_type
        .as_deref()
        .map_or(meta.is_date_field, is_mssql_temporal_type)
}

pub(super) fn is_mssql_string_type(sql_type: &str) -> bool {
    is_mssql_temporal_type(sql_type)
        || matches!(
            sql_type.split('(').next().unwrap_or_default(),
            "CHAR" | "NCHAR" | "VARCHAR" | "NVARCHAR" | "TEXT" | "NTEXT"
        )
}

pub(crate) fn is_mssql_temporal_type(sql_type: &str) -> bool {
    matches!(
        sql_type.split('(').next().unwrap_or_default(),
        "DATE" | "TIME" | "DATETIME" | "SMALLDATETIME" | "DATETIME2" | "DATETIMEOFFSET"
    )
}

/// Parse and canonicalize a physical SQL Server type declaration.
pub(super) fn parse_mssql_type(lit: &syn::LitStr) -> syn::Result<String> {
    let value = lit.value();
    let value = value.trim().to_ascii_uppercase();
    if matches!(
        value.as_str(),
        "BIGINT"
            | "INT"
            | "SMALLINT"
            | "TINYINT"
            | "TEXT"
            | "NTEXT"
            | "DATE"
            | "TIME"
            | "DATETIME"
            | "SMALLDATETIME"
            | "DATETIME2"
            | "DATETIMEOFFSET"
    ) {
        return Ok(value);
    }
    if let Some((base, length)) = value.split_once('(')
        && let Some(length) = length.strip_suffix(')')
    {
        let base = base.trim();
        let maximum = match base {
            "CHAR" | "VARCHAR" => 8000,
            "NCHAR" | "NVARCHAR" => 4000,
            _ => 0,
        };
        let length = length.trim();
        if matches!(base, "TIME" | "DATETIME2" | "DATETIMEOFFSET")
            && let Ok(scale) = length.parse::<u8>()
            && scale <= 7
        {
            return Ok(format!("{base}({scale})"));
        }
        if maximum != 0 {
            if length == "MAX" && matches!(base, "VARCHAR" | "NVARCHAR") {
                return Ok(format!("{base}(MAX)"));
            }
            if let Ok(length) = length.parse::<u16>()
                && (1..=maximum).contains(&length)
            {
                return Ok(format!("{base}({length})"));
            }
        }
    }
    Err(syn::Error::new_spanned(
        lit,
        "expected an integer type, CHAR(n), NCHAR(n), VARCHAR(n|MAX), NVARCHAR(n|MAX), TEXT, NTEXT, DATE, TIME, DATETIME, SMALLDATETIME, DATETIME2, or DATETIMEOFFSET (scale 0–7 where supported)",
    ))
}

pub(crate) fn rust_type_to_sql_type(
    backend: BackendKind,
    ty: &syn::Type,
    meta: &FieldMetadata,
) -> String {
    if backend == BackendKind::Mssql
        && let Some(sql_type) = &meta.mssql_type
    {
        return sql_type.clone();
    }
    if backend == BackendKind::Mssql
        && meta
            .auto_generated
            .is_some_and(super::metadata::AutoGeneratedMode::is_mssql_identity)
        && let Some((_, expected_sql_type)) = super::field_attrs::mssql_identity_integer_spec(ty)
    {
        return expected_sql_type.to_owned();
    }
    if meta.enum_text {
        return super::enum_text::sql_type(backend).to_owned();
    }
    if meta.time_offset_datetime {
        return match backend {
            BackendKind::Sqlite => "TEXT",
            BackendKind::Postgres => "TIMESTAMPTZ",
            BackendKind::Mssql => "DATETIMEOFFSET",
        }
        .to_owned();
    }
    // Handle Option<T> by unwrapping
    let inner_type = if is_option_type(ty) {
        if let syn::Type::Path(type_path) = ty {
            if let Some(segment) = type_path.path.segments.last() {
                if let syn::PathArguments::AngleBracketed(args) = &segment.arguments {
                    if let Some(syn::GenericArgument::Type(inner)) = args.args.first() {
                        inner
                    } else {
                        ty
                    }
                } else {
                    ty
                }
            } else {
                ty
            }
        } else {
            ty
        }
    } else {
        ty
    };

    // Check field metadata first
    if let Some(spatial) = &meta.spatial {
        return match backend {
            BackendKind::Postgres => {
                format!("geometry({},{})", spatial.geometry_type, spatial.srid)
            }
            BackendKind::Sqlite => "TEXT".to_string(),
            BackendKind::Mssql => "NVARCHAR(MAX)".to_string(),
        };
    }
    if meta.is_boolean_field {
        return match backend {
            BackendKind::Postgres => "BOOLEAN",
            BackendKind::Mssql => "BIT",
            BackendKind::Sqlite => "INTEGER",
        }
        .to_string();
    }
    if meta.is_json_field {
        return match backend {
            BackendKind::Postgres => "JSONB",
            BackendKind::Mssql => "NVARCHAR(MAX)",
            BackendKind::Sqlite => "TEXT",
        }
        .to_string();
    }
    if backend == BackendKind::Mssql
        && let Some(sql_type) = chrono_temporal_type(inner_type)
    {
        return sql_type.to_owned();
    }
    if meta.is_date_field {
        return match backend {
            BackendKind::Postgres => "TIMESTAMPTZ",
            BackendKind::Mssql => "DATETIME2",
            BackendKind::Sqlite => "TEXT",
        }
        .to_string();
    }
    if meta.mssql_money {
        return "MONEY".to_string();
    }
    if let Some((precision, scale)) = meta.decimal {
        return match backend {
            BackendKind::Sqlite => "INTEGER".to_string(),
            BackendKind::Postgres => format!("NUMERIC({precision},{scale})"),
            BackendKind::Mssql => format!("DECIMAL({precision},{scale})"),
        };
    }

    // Infer from Rust type first (so f64 becomes REAL not INTEGER for "number" filter)
    if let syn::Type::Path(type_path) = inner_type
        && let Some(segment) = type_path.path.segments.last()
    {
        let type_name = segment.ident.to_string();
        match type_name.as_str() {
            "String" | "str" => {
                return if backend == BackendKind::Mssql {
                    "NVARCHAR(MAX)"
                } else {
                    "TEXT"
                }
                .to_string();
            }
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
                return match backend {
                    BackendKind::Postgres => "BIGINT",
                    BackendKind::Mssql => "BIGINT",
                    BackendKind::Sqlite => "INTEGER",
                }
                .to_string();
            }
            "f32" | "f64" => {
                return match backend {
                    BackendKind::Postgres => "DOUBLE PRECISION",
                    BackendKind::Mssql => "FLOAT",
                    BackendKind::Sqlite => "REAL",
                }
                .to_string();
            }
            "bool" => {
                return match backend {
                    BackendKind::Postgres => "BOOLEAN",
                    BackendKind::Mssql => "BIT",
                    BackendKind::Sqlite => "INTEGER",
                }
                .to_string();
            }
            "Vec" => {
                if is_byte_vec_type(inner_type) {
                    return match backend {
                        BackendKind::Postgres => "BYTEA",
                        BackendKind::Mssql => "VARBINARY(MAX)",
                        BackendKind::Sqlite => "BLOB",
                    }
                    .to_string();
                }
                return match backend {
                    BackendKind::Postgres => "JSONB",
                    BackendKind::Mssql => "NVARCHAR(MAX)",
                    BackendKind::Sqlite => "TEXT",
                }
                .to_string();
            }
            "Uuid" => {
                return match backend {
                    BackendKind::Postgres => "UUID",
                    BackendKind::Mssql => "UNIQUEIDENTIFIER",
                    BackendKind::Sqlite => "TEXT",
                }
                .to_string();
            }
            "DateTime" => {
                return match backend {
                    BackendKind::Postgres => "TIMESTAMPTZ",
                    BackendKind::Mssql => "DATETIME2",
                    BackendKind::Sqlite => "TEXT",
                }
                .to_string();
            }
            // `TEXT` is a deprecated SQL Server type that cannot be
            // compared or sorted.
            _ if backend == BackendKind::Mssql => return "NVARCHAR(MAX)".to_string(),
            _ => return "TEXT".to_string(),
        }
    }

    if backend == BackendKind::Mssql {
        "NVARCHAR(MAX)"
    } else {
        "TEXT"
    }
    .to_string()
}

pub(super) fn decimal_default_sql(
    backend: BackendKind,
    value: &str,
    precision: u8,
    scale: u8,
    span: proc_macro2::Span,
) -> syn::Result<String> {
    use std::str::FromStr;

    let parsed = rust_decimal::Decimal::from_str(value)
        .map_err(|_| syn::Error::new(span, "decimal defaults must be exact decimal literals"))?;
    let mut normalized = parsed;
    normalized.rescale(u32::from(scale));
    if normalized != parsed
        || normalized.mantissa().unsigned_abs().to_string().len() > usize::from(precision)
        || (backend == BackendKind::Mssql
            && precision == 19
            && scale == 4
            && i64::try_from(normalized.mantissa()).is_err())
    {
        return Err(syn::Error::new(
            span,
            "decimal default exceeds its declared precision or scale",
        ));
    }
    match backend {
        BackendKind::Sqlite => i64::try_from(normalized.mantissa())
            .map(|value| value.to_string())
            .map_err(|_| syn::Error::new(span, "decimal default exceeds SQLite's exact range")),
        BackendKind::Postgres | BackendKind::Mssql => Ok(normalized.to_string()),
    }
}
