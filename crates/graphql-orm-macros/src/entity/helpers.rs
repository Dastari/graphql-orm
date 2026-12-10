use super::field_attrs::parse_field_metadata;
use super::metadata::{FieldMetadata, LifetimeMetadata, ParsedField};
use super::sql_types::{
    is_byte_vec_type, is_option_type, is_string_type, is_uuid_type, option_inner_type,
    type_path_last_ident,
};
use crate::backend::{
    BackendKind, backend_current_epoch_expr, backend_current_offset_datetime_expr,
    backend_current_timestamp_expr, backend_render_identifier_path,
};
use crate::{Case, Casing};
use quote::quote;
use syn::Field;

pub(super) fn validate_search_weight(value: &str, span: proc_macro2::Span) -> syn::Result<()> {
    match value {
        "A" | "B" | "C" | "D" => Ok(()),
        _ => Err(syn::Error::new(
            span,
            "search weight must be one of \"A\", \"B\", \"C\", or \"D\"",
        )),
    }
}

pub(super) fn validate_search_json_path(value: &str, span: proc_macro2::Span) -> syn::Result<()> {
    if !value.starts_with('$') {
        return Err(syn::Error::new(
            span,
            "search_json path must start with `$`",
        ));
    }

    let mut saw_segment = false;
    let mut index = 1;
    while index < value.len() {
        let remainder = &value[index..];
        if remainder.starts_with('.') {
            index += 1;
            let field_start = index;
            while index < value.len() {
                let ch = value[index..].chars().next().unwrap_or_default();
                if ch == '.' || ch == '[' {
                    break;
                }
                if !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
                    return Err(syn::Error::new(
                        span,
                        "unsupported search_json path field character; field names may contain ASCII letters, digits, underscores, and hyphens",
                    ));
                }
                index += ch.len_utf8();
            }
            if field_start == index {
                return Err(syn::Error::new(
                    span,
                    "search_json path field segments cannot be empty",
                ));
            }
            saw_segment = true;
        } else if remainder.starts_with("[*]") {
            index += 3;
            saw_segment = true;
        } else {
            return Err(syn::Error::new(
                span,
                "unsupported search_json path syntax; supported forms include $.field, $.nested.field, $.array[*].field, and $[*].field",
            ));
        }
    }

    if !saw_segment {
        return Err(syn::Error::new(
            span,
            "search_json path must select at least one field or wildcard",
        ));
    }

    Ok(())
}

pub(super) fn search_weight_tokens(
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    validate_search_weight(value, span)?;
    Ok(match value {
        "A" => quote! { ::graphql_orm::graphql::orm::SearchWeight::A },
        "B" => quote! { ::graphql_orm::graphql::orm::SearchWeight::B },
        "C" => quote! { ::graphql_orm::graphql::orm::SearchWeight::C },
        "D" => quote! { ::graphql_orm::graphql::orm::SearchWeight::D },
        // The validator above accepts exactly the match arms listed here.
        _ => unreachable!(),
    })
}

pub(super) fn validate_spatial_geometry_type(
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<()> {
    match value {
        "Geometry" | "Point" | "LineString" | "Polygon" | "MultiPoint" | "MultiLineString"
        | "MultiPolygon" | "GeometryCollection" => Ok(()),
        _ => Err(syn::Error::new(
            span,
            "unsupported spatial geometry_type; expected Geometry, Point, LineString, Polygon, MultiPoint, MultiLineString, MultiPolygon, or GeometryCollection",
        )),
    }
}

pub(crate) fn validate_semantic_description(
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<()> {
    let invalid_character = |character: char| {
        character.is_control()
            || matches!(
                character,
                '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'
            )
    };
    if value.trim().is_empty()
        || value.trim() != value
        || value.len() > 1024
        || value.chars().any(invalid_character)
    {
        return Err(syn::Error::new(
            span,
            "semantic descriptions must be trimmed, non-empty, at most 1024 bytes, and contain no control or directional characters",
        ));
    }
    Ok(())
}

pub(crate) fn validate_semantic_classification(
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<()> {
    match value {
        "public" | "internal" | "confidential" | "restricted" | "secret" => Ok(()),
        _ => Err(syn::Error::new(
            span,
            "semantic classification must be public, internal, confidential, restricted, or secret",
        )),
    }
}

pub(crate) fn semantic_classification_rank(value: &str) -> u8 {
    match value {
        "public" => 0,
        "internal" => 1,
        "confidential" => 2,
        "restricted" => 3,
        "secret" => 4,
        _ => unreachable!("classification is validated before ranking"),
    }
}

pub(crate) fn semantic_doc_description(attrs: &[syn::Attribute]) -> syn::Result<Option<String>> {
    let mut lines: Vec<String> = Vec::new();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("doc")) {
        let syn::Meta::NameValue(value) = &attr.meta else {
            continue;
        };
        let syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(value),
            ..
        }) = &value.value
        else {
            return Err(syn::Error::new_spanned(
                attr,
                "documentation must be a string",
            ));
        };
        let line = value.value();
        let line = line.trim();
        if !line.is_empty() {
            lines.push(line.to_owned());
        }
    }
    if lines.is_empty() {
        return Ok(None);
    }
    let description = lines.join(" ");
    validate_semantic_description(&description, proc_macro2::Span::call_site())?;
    Ok(Some(description))
}

pub(crate) fn humanize_identifier(value: &str) -> String {
    let words = value.to_case(Case::Title);
    if words.is_empty() {
        "GraphQL value".to_owned()
    } else {
        words
    }
}

pub(crate) fn semantic_classification_tokens(
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    validate_semantic_classification(value, span)?;
    Ok(match value {
        "public" => quote! { ::graphql_orm::graphql::orm::GraphqlSemanticClassification::Public },
        "internal" => {
            quote! { ::graphql_orm::graphql::orm::GraphqlSemanticClassification::Internal }
        }
        "confidential" => {
            quote! { ::graphql_orm::graphql::orm::GraphqlSemanticClassification::Confidential }
        }
        "restricted" => {
            quote! { ::graphql_orm::graphql::orm::GraphqlSemanticClassification::Restricted }
        }
        "secret" => quote! { ::graphql_orm::graphql::orm::GraphqlSemanticClassification::Secret },
        // The validator above accepts exactly the match arms listed here.
        _ => unreachable!(),
    })
}

pub(crate) fn spatial_geometry_type_tokens(
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    validate_spatial_geometry_type(value, span)?;
    Ok(match value {
        "Geometry" => quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::Geometry },
        "Point" => quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::Point },
        "LineString" => quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::LineString },
        "Polygon" => quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::Polygon },
        "MultiPoint" => quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::MultiPoint },
        "MultiLineString" => {
            quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::MultiLineString }
        }
        "MultiPolygon" => {
            quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::MultiPolygon }
        }
        "GeometryCollection" => {
            quote! { ::graphql_orm::graphql::orm::SpatialGeometryType::GeometryCollection }
        }
        // The validator above accepts exactly the match arms listed here.
        _ => unreachable!(),
    })
}

fn to_snake_case(s: &str) -> String {
    s.to_case(Case::Snake)
}

fn is_rust_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "as" | "break"
            | "const"
            | "continue"
            | "crate"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "async"
            | "await"
            | "dyn"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "macro"
            | "override"
            | "priv"
            | "try"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
    )
}

/// The `<Entity>OrderField` variant for one generated order-input field.
pub(crate) fn order_field_variant(order_field: &syn::Ident) -> syn::Ident {
    use syn::ext::IdentExt as _;
    // Order-input names have already passed rust_ident_from_graphql_name.
    syn::Ident::new(
        &order_field.unraw().to_string().to_case(Case::Pascal),
        order_field.span(),
    )
}

pub(crate) fn rust_ident_from_graphql_name(
    graphql_name: &str,
    span: proc_macro2::Span,
) -> syn::Result<syn::Ident> {
    let snake = to_snake_case(graphql_name);
    let name = if is_rust_keyword(&snake) {
        format!("r#{snake}")
    } else {
        snake
    };
    let mut ident = syn::parse_str::<syn::Ident>(&name).map_err(|_| {
        syn::Error::new(
            span,
            format!("ordering field `{graphql_name}` cannot form a Rust identifier"),
        )
    })?;
    ident.set_span(span);
    Ok(ident)
}

pub(crate) fn relation_target_ident(
    name: &str,
    span: proc_macro2::Span,
) -> syn::Result<syn::Ident> {
    use syn::ext::IdentExt as _;
    use syn::parse::Parser as _;

    let mut ident = syn::Ident::parse_any.parse_str(name).map_err(|_| {
        syn::Error::new(
            span,
            "relation target must be a single Rust type identifier here",
        )
    })?;
    ident.set_span(span);
    Ok(ident)
}

pub(crate) fn relation_delete_policy_tokens(
    policy: Option<&str>,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    match policy.unwrap_or("restrict") {
        "restrict" => Ok(quote! { ::graphql_orm::graphql::orm::DeletePolicy::Restrict }),
        "cascade" => Ok(quote! { ::graphql_orm::graphql::orm::DeletePolicy::Cascade }),
        "set_null" => Ok(quote! { ::graphql_orm::graphql::orm::DeletePolicy::SetNull }),
        other => Err(syn::Error::new(
            span,
            format!(
                "unsupported relation on_delete policy '{other}'; expected 'restrict', 'cascade', or 'set_null'"
            ),
        )),
    }
}

pub(crate) fn relation_change_propagation_tokens(
    propagation: Option<&str>,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    match propagation.unwrap_or("none") {
        "none" => Ok(quote! { ::graphql_orm::graphql::orm::RelationChangePropagation::None }),
        "up" => Ok(quote! { ::graphql_orm::graphql::orm::RelationChangePropagation::Up }),
        other => Err(syn::Error::new(
            span,
            format!(
                "unsupported relation propagate_change value '{other}'; expected 'none' or 'up'"
            ),
        )),
    }
}

pub(super) fn backup_policy_tokens(
    policy: Option<&str>,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    match policy.unwrap_or("include") {
        "include" => Ok(quote! { ::graphql_orm::graphql::orm::ColumnBackupPolicy::Include }),
        "exclude" => Ok(quote! { ::graphql_orm::graphql::orm::ColumnBackupPolicy::Exclude }),
        "redact" => Ok(quote! { ::graphql_orm::graphql::orm::ColumnBackupPolicy::Redact }),
        other => Err(syn::Error::new(
            span,
            format!(
                "unsupported backup policy '{other}'; expected 'include', 'exclude', or 'redact'"
            ),
        )),
    }
}

pub(super) fn backup_value_kind_tokens(
    ty: &syn::Type,
    meta: &FieldMetadata,
) -> proc_macro2::TokenStream {
    if meta.decimal.is_some() {
        return quote! { ::graphql_orm::graphql::orm::BackupValueKind::Decimal };
    }
    if meta.is_json_field {
        return quote! { ::graphql_orm::graphql::orm::BackupValueKind::Json };
    }
    if meta.is_boolean_field {
        return quote! { ::graphql_orm::graphql::orm::BackupValueKind::Bool };
    }
    if meta.is_date_field {
        return quote! { ::graphql_orm::graphql::orm::BackupValueKind::String };
    }
    if is_uuid_type(ty) {
        return quote! { ::graphql_orm::graphql::orm::BackupValueKind::Uuid };
    }
    if is_byte_vec_type(ty) {
        return quote! { ::graphql_orm::graphql::orm::BackupValueKind::Bytes };
    }

    let inner_type = option_inner_type(ty).unwrap_or(ty);
    // `Option<Vec<u8>>` stores BYTEA/BLOB (see the SQL type inference); its logical kind must be
    // Bytes as well, not the generic `Vec` -> Json fallback.
    if is_byte_vec_type(inner_type) {
        return quote! { ::graphql_orm::graphql::orm::BackupValueKind::Bytes };
    }
    if let Some(ident) = type_path_last_ident(inner_type) {
        return match ident.to_string().as_str() {
            "bool" => quote! { ::graphql_orm::graphql::orm::BackupValueKind::Bool },
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
                quote! { ::graphql_orm::graphql::orm::BackupValueKind::Integer }
            }
            "f32" | "f64" => quote! { ::graphql_orm::graphql::orm::BackupValueKind::Float },
            "Vec" => quote! { ::graphql_orm::graphql::orm::BackupValueKind::Json },
            _ => quote! { ::graphql_orm::graphql::orm::BackupValueKind::String },
        };
    }

    quote! { ::graphql_orm::graphql::orm::BackupValueKind::String }
}

pub(super) fn validate_relation_delete_policy(
    struct_name: &syn::Ident,
    field: &Field,
    field_meta: &FieldMetadata,
    parsed_fields: &[ParsedField],
) -> syn::Result<()> {
    if field_meta.relation_on_delete.as_deref() != Some("set_null") {
        return Ok(());
    }

    let source_column = field_meta
        .relation_from
        .clone()
        .unwrap_or_else(|| default_relation_source_field(parsed_fields));
    let source_field = parsed_fields
        .iter()
        .find(|parsed| {
            parsed
                .field
                .ident
                .as_ref()
                .is_some_and(|ident| ident == &source_column)
        })
        .ok_or_else(|| {
            syn::Error::new_spanned(
                field,
                format!(
                    "Relation '{}' references unknown source field '{}' on '{}'",
                    field
                        .ident
                        .as_ref()
                        .map(|ident| ident.to_string())
                        .unwrap_or_default(),
                    source_column,
                    struct_name
                ),
            )
        })?;

    if !is_option_type(&source_field.field.ty) {
        return Err(syn::Error::new_spanned(
            field,
            format!(
                "relation on_delete = \"set_null\" requires nullable source field '{}.{}'",
                struct_name, source_column
            ),
        ));
    }

    Ok(())
}

/// Wrap a value expression with a synchronous read transform.
///
/// The transform function must have the signature: `fn(String) -> String`
///
/// If `transform_read` is None, returns the original expression unchanged.
pub(crate) fn maybe_wrap_read_transform(
    expr: proc_macro2::TokenStream,
    transform_read: &Option<String>,
) -> proc_macro2::TokenStream {
    match transform_read {
        Some(path_str) => {
            let path: syn::Path =
                syn::parse_str(path_str).unwrap_or_else(|_| syn::parse_quote!(unknown_transform));
            quote! {
                {
                    let __raw_val = #expr;
                    #path(__raw_val)
                }
            }
        }
        None => expr,
    }
}

/// The physical column of an implicit `id` key: the persisted scalar field
/// named `id`, when no field declares `#[primary_key]`.
pub(crate) fn implicit_id_db_column(parsed_fields: &[ParsedField]) -> Option<String> {
    parsed_fields
        .iter()
        .find(|parsed| {
            !parsed.meta.is_relation
                && !parsed.meta.skip_db
                && parsed
                    .field
                    .ident
                    .as_ref()
                    .is_some_and(|ident| ident == "id")
        })
        .map(|parsed| {
            parsed
                .meta
                .db_column
                .clone()
                .unwrap_or_else(|| "id".to_string())
        })
}

/// The Rust field that a relation without `from` uses as its source key: the
/// first `#[primary_key]` field, or the implicit `id` key.
pub(crate) fn default_relation_source_field(parsed_fields: &[ParsedField]) -> String {
    parsed_fields
        .iter()
        .find(|parsed| parsed.meta.is_primary_key)
        .and_then(|parsed| parsed.field.ident.as_ref())
        .map(|ident| ident.to_string())
        .unwrap_or_else(|| "id".to_string())
}

pub(super) struct DefaultSort {
    pub(super) sql: String,
    pub(super) terms: Vec<(String, String, bool)>,
}

/// Render physical columns with optional ASC or DESC. Validate every term
/// before passing it to the dialect's identifier renderer.
pub(super) fn render_default_sort(
    backend: BackendKind,
    table: &str,
    literal: &syn::LitStr,
    columns: &[String],
) -> syn::Result<DefaultSort> {
    use crate::backend::{identifier_path_parts, identifier_path_prefix, same_identifier_part};

    let malformed = || {
        syn::Error::new(
            literal.span(),
            "default_sort expects comma-separated columns with optional ASC or DESC",
        )
    };
    let raw = literal.value();
    if raw.len() > 4096
        || raw
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(malformed());
    }
    let mut rest = raw.trim_start();
    let mut sql = Vec::new();
    let mut terms = Vec::new();
    let table_parts: Vec<_> = identifier_path_parts(backend, table).collect();
    loop {
        let (column, after_column) = identifier_path_prefix(backend, rest).ok_or_else(malformed)?;
        let trimmed = after_column.trim_start();
        let (direction, next) = match trimmed.split_once(',') {
            Some((term, next)) => (term.trim_end(), Some(next)),
            None => (trimmed.trim_end(), None),
        };
        if !direction.is_empty() {
            if trimmed.len() == after_column.len() || direction.contains(char::is_whitespace) {
                return Err(malformed());
            }
            if !direction.eq_ignore_ascii_case("ASC") && !direction.eq_ignore_ascii_case("DESC") {
                return Err(syn::Error::new(
                    literal.span(),
                    format!("default_sort direction `{direction}` must be ASC or DESC"),
                ));
            }
        }

        let mut parts: Vec<_> = identifier_path_parts(backend, column).collect();
        let part = parts.pop().ok_or_else(malformed)?;
        let qualified_by_entity = parts.len() <= table_parts.len()
            && parts
                .iter()
                .rev()
                .zip(table_parts.iter().rev())
                .all(|(actual, expected)| same_identifier_part(backend, actual, expected));
        let declared = columns
            .iter()
            .find(|declared| same_identifier_part(backend, declared, part))
            .filter(|_| qualified_by_entity)
            .ok_or_else(|| {
                syn::Error::new(
                    literal.span(),
                    format!(
                        "default_sort column `{column}` is not a persisted column of this entity"
                    ),
                )
            })?;
        let expression = backend_render_identifier_path(backend, column);
        let mut term = expression.clone();
        if !direction.is_empty() {
            term.push(' ');
            term.push_str(direction);
        }
        sql.push(term);
        terms.push((
            declared.clone(),
            expression,
            direction.eq_ignore_ascii_case("DESC"),
        ));
        let Some(next) = next else { break };
        rest = next.trim_start();
    }
    Ok(DefaultSort {
        sql: sql.join(", "),
        terms,
    })
}

/// `ORDER BY` text for an omitted `default_sort`: every primary-key column in
/// declaration order. `columns` hold each key's identity as `PRIMARY_KEYS`
/// stores it.
pub(super) fn primary_key_default_sort(backend: BackendKind, columns: &[String]) -> String {
    columns
        .iter()
        .map(|column| backend_render_identifier_path(backend, column))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Validates a declared lifetime field and returns its client-metadata value.
pub(super) fn lifetime_tokens(
    lifetime: &LifetimeMetadata,
    field: &syn::Field,
    field_meta: &FieldMetadata,
    graphql_name: &str,
    type_name: &str,
    classification: &str,
) -> syn::Result<proc_macro2::TokenStream> {
    let refuse = |message: &str| Err(syn::Error::new(lifetime.span, message));
    if field_meta.graphql_skip || field_meta.read_policy.is_some() || classification == "secret" {
        return refuse(
            "lifetime field must be a public field without a read_policy and not classified secret",
        );
    }
    let inner = option_inner_type(&field.ty).unwrap_or(&field.ty);
    let utc = quote!(#inner).to_string().contains("Utc");
    let encoding = match (type_name, lifetime.format.as_deref()) {
        ("DateTime", None | Some("rfc3339_utc")) if utc => "Rfc3339Utc",
        ("OffsetDateTime", None | Some("rfc3339_utc")) if field_meta.time_offset_datetime => {
            "Rfc3339Utc"
        }
        ("OffsetDateTime", _) => {
            return refuse(
                "an OffsetDateTime lifetime field requires time_offset_datetime and format rfc3339_utc",
            );
        }
        ("DateTime", _) => {
            return refuse(
                "a DateTime lifetime field must be DateTime<Utc> with format rfc3339_utc",
            );
        }
        ("i32" | "i64" | "u32", Some("unix_seconds")) => "UnixSeconds",
        ("i64", Some("unix_milliseconds")) => "UnixMilliseconds",
        ("i32" | "i64" | "u32", _) => {
            return refuse(
                "an integer lifetime field requires format = \"unix_seconds\" (or \"unix_milliseconds\" for i64)",
            );
        }
        ("String", Some("rfc3339_utc")) => "Rfc3339Utc",
        ("String", Some("sqlite_utc_text")) => "SqliteUtcText",
        ("String", _) => {
            return refuse(
                "a String lifetime field requires format = \"rfc3339_utc\" or \"sqlite_utc_text\"",
            );
        }
        _ => {
            return refuse(
                "lifetime field must be DateTime<Utc>, an opted-in OffsetDateTime, an integer of Unix time, or a String timestamp",
            );
        }
    };
    let encoding = syn::Ident::new(encoding, lifetime.span);
    Ok(quote! {
        ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlEntityLifetimeMetadata::new(
            #graphql_name,
            ::graphql_orm::graphql::orm::GraphqlLifetimeEncoding::#encoding,
        ))
    })
}

/// Compile-time SQL expression for updating an entity's `updated_at` column.
pub(crate) fn current_updated_at_expr(
    backend: BackendKind,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
) -> syn::Result<&'static str> {
    for field in fields {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        let meta = parse_field_metadata(field)?;
        if !meta
            .timestamp_behavior(&ident.to_string())
            .update_updated_at
        {
            continue;
        }
        if meta.time_offset_datetime {
            return Ok(backend_current_offset_datetime_expr(backend));
        } else if is_string_type(&field.ty)
            || meta
                .mssql_type
                .as_deref()
                .is_some_and(super::sql_types::is_mssql_string_type)
        {
            return Ok(backend_current_timestamp_expr(
                backend,
                super::sql_types::native_timestamp_column(&meta),
            ));
        } else {
            break;
        }
    }
    Ok(backend_current_epoch_expr(backend))
}
