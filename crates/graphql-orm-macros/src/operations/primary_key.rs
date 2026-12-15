use super::queries;
use super::sql_binds::push_field_sql_value_tokens;
use crate::backend::{BackendKind, backend_render_key_where_clause};
use crate::entity::{
    FieldMetadata, decimal_definition_tokens, is_bool_type, is_byte_vec_type, is_string_type,
    is_uuid_type, option_inner_type, parse_field_metadata,
};
use crate::naming::{GraphqlNameCase, apply_graphql_case, graphql_field_name};
use quote::quote;
use std::collections::HashMap;
use syn::Field;

/// The keyset value of an `enum_text` field bound as `value`: its stored text.
pub(super) fn enum_text_keyset_value() -> proc_macro2::TokenStream {
    quote! {
        ::graphql_orm::graphql::pagination::KeysetValue::String(::std::borrow::ToOwned::to_owned(
            ::graphql_orm::graphql::orm::__enum_text_name(*value),
        ))
    }
}

pub(crate) fn runtime_keyset_value(
    ty: &syn::Type,
    meta: &FieldMetadata,
) -> Option<proc_macro2::TokenStream> {
    let (inner, optional) = option_inner_type(ty)
        .map(|inner| (inner, true))
        .unwrap_or((ty, false));
    let type_name = quote! { #inner }.to_string().replace(' ', "");
    let value = if let Some(normalizer) = &meta.sort_normalizer {
        quote! {
            ::graphql_orm::graphql::pagination::KeysetValue::Bytes(
                ::graphql_orm::graphql::orm::__compute_sort_key::<#normalizer>(value.as_str())
            )
        }
    } else if meta.decimal.is_some() && !meta.mssql_money {
        let definition = decimal_definition_tokens(meta);
        quote! {
            ::graphql_orm::graphql::pagination::KeysetValue::String(
                ::graphql_orm::graphql::orm::canonical_runtime_decimal(
                    ::graphql_orm::graphql::orm::DecimalValue::new(*value, #definition).ok()?
                )
            )
        }
    } else if meta.enum_text {
        enum_text_keyset_value()
    } else if is_string_type(inner) {
        quote! { ::graphql_orm::graphql::pagination::KeysetValue::String(value.clone()) }
    } else if is_byte_vec_type(inner) {
        quote! { ::graphql_orm::graphql::pagination::KeysetValue::Bytes(value.clone()) }
    } else if is_uuid_type(inner) {
        quote! { ::graphql_orm::graphql::pagination::KeysetValue::Uuid(value.to_string()) }
    } else if is_bool_type(inner) {
        quote! { ::graphql_orm::graphql::pagination::KeysetValue::Bool(*value) }
    } else if matches!(type_name.as_str(), "f32" | "f64") {
        quote! { ::graphql_orm::graphql::pagination::KeysetValue::Float(*value as f64) }
    } else if matches!(
        type_name.as_str(),
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32"
    ) {
        quote! { ::graphql_orm::graphql::pagination::KeysetValue::Int(*value as i64) }
    } else {
        return None;
    };
    Some(if optional {
        quote! { match value.as_ref() { ::std::option::Option::Some(value) => #value, ::std::option::Option::None => ::graphql_orm::graphql::pagination::KeysetValue::Null } }
    } else {
        value
    })
}

pub(super) fn semantic_argument_description(value: &str) -> String {
    let mut output = String::new();
    for (index, character) in value.chars().enumerate() {
        if index > 0 && character.is_uppercase() {
            output.push(' ');
        }
        if index == 0 {
            output.extend(character.to_uppercase());
        } else {
            output.extend(character.to_lowercase());
        }
    }
    output
}

#[derive(Clone)]
pub(crate) struct PrimaryKeyField {
    pub(crate) field_name: syn::Ident,
    pub(crate) field_type: syn::Type,
    pub(crate) meta: FieldMetadata,
    pub(crate) rust_name: String,
    pub(crate) graphql_name: String,
}

pub(crate) fn create_input_visibility(
    meta: &FieldMetadata,
    rust_name: &str,
    auto_generated_pk: bool,
) -> bool {
    let is_timestamp = meta.timestamp_behavior(rust_name).exclude_input;
    let include_in_create =
        (!meta.is_primary_key || !auto_generated_pk) && !is_timestamp && meta.write;
    include_in_create && (!meta.skip_input || meta.input_only)
}

pub(crate) fn collect_primary_key_fields(
    struct_name: &syn::Ident,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
) -> syn::Result<Vec<PrimaryKeyField>> {
    let mut primary_keys = Vec::new();
    let mut fallback_id: Option<PrimaryKeyField> = None;

    for field in fields {
        let Some(field_name) = field.ident.clone() else {
            continue;
        };
        let meta = parse_field_metadata(field)?;
        if meta.is_relation || meta.skip_db {
            continue;
        }

        let rust_name = field_name.to_string();
        let graphql_name =
            graphql_field_name(&meta, &rust_name, graphql_rename_fields, serde_rename_all);
        let key = PrimaryKeyField {
            field_name,
            field_type: field.ty.clone(),
            meta: meta.clone(),
            rust_name,
            graphql_name,
        };

        if meta.is_primary_key {
            primary_keys.push(key);
        } else if key.rust_name == "id" {
            fallback_id = Some(key);
        }
    }

    if primary_keys.is_empty() {
        if let Some(fallback_id) = fallback_id {
            primary_keys.push(fallback_id);
        } else {
            primary_keys.push(PrimaryKeyField {
                field_name: syn::Ident::new("id", struct_name.span()),
                field_type: syn::parse_quote!(::std::string::String),
                meta: FieldMetadata::default(),
                rust_name: "id".to_string(),
                graphql_name: "id".to_string(),
            });
        }
    }

    Ok(primary_keys)
}

pub(super) fn resolve_schema_column_name(
    name: &str,
    field_columns: &HashMap<String, String>,
) -> String {
    field_columns
        .get(name)
        .cloned()
        .unwrap_or_else(|| name.to_string())
}

/// The keyset order fingerprint a generated keyset cursor is bound to:
/// each order column with its direction and null placement, primary-key
/// suffix included. `KEYSET_FINGERPRINT` and the interpretation fingerprint
/// (#671) both use it, so they cannot drift apart.
pub(super) fn keyset_order_fingerprint(
    parts: &[(syn::Ident, syn::Type, String, bool, bool)],
) -> String {
    let parts = parts
        .iter()
        .map(|(_, _, column, ascending, nulls_first)| {
            format!(
                "{}:{}:{}",
                column,
                if *ascending { "asc" } else { "desc" },
                if *nulls_first {
                    "nulls_first"
                } else {
                    "nulls_last"
                }
            )
        })
        .collect::<Vec<_>>();
    format!("v1:{}", parts.join(","))
}

pub(super) fn parse_keyset_parts(
    struct_name: &syn::Ident,
    entity_meta: &crate::entity::EntityMetadata,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    resolved_derived_scalars: &[crate::derived_scalar::ResolvedDerivedScalar],
    primary_key_fields: &[PrimaryKeyField],
    has_composite_primary_key: bool,
) -> syn::Result<Option<Vec<queries::KeysetPart>>> {
    let keyset_parts: Option<Vec<queries::KeysetPart>> = if let Some(config) =
        entity_meta.keyset.as_deref()
    {
        let keyset_span = entity_meta
            .keyset_span
            .unwrap_or_else(|| struct_name.span());
        let mut parts = Vec::new();
        for raw in config.split(',') {
            let tokens = raw.split_whitespace().collect::<Vec<_>>();
            if !matches!(tokens.len(), 2 | 4)
                || !matches!(tokens[1].to_ascii_lowercase().as_str(), "asc" | "desc")
            {
                return Err(syn::Error::new(
                    keyset_span,
                    "keyset entries must use `field asc|desc [nulls first|last]`",
                ));
            }
            let nulls_first = match tokens.get(2..4) {
                Some([nulls, first])
                    if nulls.eq_ignore_ascii_case("nulls")
                        && first.eq_ignore_ascii_case("first") =>
                {
                    true
                }
                Some([nulls, last])
                    if nulls.eq_ignore_ascii_case("nulls") && last.eq_ignore_ascii_case("last") =>
                {
                    false
                }
                None => false,
                _ => {
                    return Err(syn::Error::new(
                        keyset_span,
                        "keyset null ordering must be `nulls first` or `nulls last`",
                    ));
                }
            };
            if let Some((field, ident)) = fields.iter().find_map(|field| {
                let ident = field.ident.as_ref()?;
                (ident == tokens[0]).then_some((field, ident))
            }) {
                let meta = parse_field_metadata(field)?;
                if meta.is_relation || meta.skip_db {
                    return Err(syn::Error::new_spanned(
                        field,
                        "keyset fields must be persisted scalar fields",
                    ));
                }
                let db_col = meta
                    .db_column
                    .clone()
                    .unwrap_or_else(|| tokens[0].to_string());
                let keyset_col = meta.resolved_sort_column(&db_col).unwrap_or(db_col);
                parts.push((
                    ident.clone(),
                    field.ty.clone(),
                    keyset_col,
                    tokens[1].eq_ignore_ascii_case("asc"),
                    nulls_first,
                ));
            } else if let Some(derived) = resolved_derived_scalars
                .iter()
                .find(|d| d.rust_name == tokens[0] || d.graphql_name == tokens[0])
            {
                if !derived.sortable {
                    return Err(syn::Error::new(
                        keyset_span,
                        format!("keyset derived_scalar `{}` must be sortable", tokens[0]),
                    ));
                }
                let ty: syn::Type = syn::parse2(derived.output_type_tokens())?;
                parts.push((
                    derived.rust_ident.clone(),
                    ty,
                    derived.keyset_column.clone(),
                    tokens[1].eq_ignore_ascii_case("asc"),
                    nulls_first,
                ));
            } else {
                return Err(syn::Error::new(
                    keyset_span,
                    format!("keyset references unknown field `{}`", tokens[0]),
                ));
            }
        }
        let complete_key_suffix = parts.len() >= primary_key_fields.len()
            && parts[parts.len().saturating_sub(primary_key_fields.len())..]
                .iter()
                .zip(primary_key_fields)
                .all(|((field, _, _, _, _), key)| field == &key.field_name);
        if !complete_key_suffix {
            return Err(syn::Error::new(
                keyset_span,
                if has_composite_primary_key {
                    "keyset order must end with every primary-key field in declaration order as a unique tiebreaker"
                } else {
                    "keyset order must end with the primary key as a unique tiebreaker"
                },
            ));
        }
        if has_composite_primary_key {
            let mut ordered_fields = std::collections::BTreeSet::new();
            for (field, _, _, _, _) in &parts {
                if !ordered_fields.insert(field.to_string()) {
                    return Err(syn::Error::new_spanned(
                        field,
                        "composite keyset order must not repeat a field",
                    ));
                }
            }
        }
        Some(parts)
    } else {
        None
    };
    Ok(keyset_parts)
}

pub(super) struct KeyTypeAndSingleQueryArgs {
    pub(super) key_type: syn::Ident,
    pub(super) key_type_definition: proc_macro2::TokenStream,
    pub(super) single_query_argument_specs: Vec<(syn::Ident, syn::Type, String)>,
    pub(super) single_query_args: Vec<proc_macro2::TokenStream>,
    pub(super) single_query_key_init: proc_macro2::TokenStream,
}

pub(super) fn emit_key_type_and_single_query_args(
    struct_name: &syn::Ident,
    primary_key_fields: &[PrimaryKeyField],
    has_composite_primary_key: bool,
    pk_type_ty: &syn::Type,
    id_arg_name: &str,
    argument_case: GraphqlNameCase,
) -> KeyTypeAndSingleQueryArgs {
    let key_type = quote::format_ident!("{}Key", struct_name);
    let key_input_name = format!("{}KeyInput", struct_name);
    let key_type_definition = if has_composite_primary_key {
        let fields = primary_key_fields
            .iter()
            .map(|field| {
                let field_name = &field.field_name;
                let field_type = &field.field_type;
                let graphql_name = &field.graphql_name;
                quote! { #[graphql(name = #graphql_name)] pub #field_name: #field_type, }
            })
            .collect::<Vec<_>>();
        quote! {
            #[derive(Clone, Debug, PartialEq, ::graphql_orm::serde::Serialize, ::graphql_orm::serde::Deserialize, ::graphql_orm::async_graphql::SimpleObject, ::graphql_orm::async_graphql::InputObject)]
            #[serde(crate = "::graphql_orm::serde")]
            #[graphql(input_name = #key_input_name)]
            pub struct #key_type {
                #(#fields)*
            }
        }
    } else {
        quote! {
            pub type #key_type = #pk_type_ty;
        }
    };
    let single_query_argument_specs = if has_composite_primary_key {
        primary_key_fields
            .iter()
            .map(|field| {
                let arg_name = apply_graphql_case(&field.graphql_name, argument_case);
                (field.field_name.clone(), field.field_type.clone(), arg_name)
            })
            .collect::<Vec<_>>()
    } else {
        vec![(
            syn::Ident::new("id", proc_macro2::Span::call_site()),
            pk_type_ty.clone(),
            id_arg_name.to_owned(),
        )]
    };
    let single_query_args = single_query_argument_specs
        .iter()
        .map(|(field_name, field_type, arg_name)| {
            let description = semantic_argument_description(arg_name);
            quote! {
                #[graphql(name = #arg_name, desc = #description)] #field_name: #field_type,
            }
        })
        .collect::<Vec<_>>();
    let single_query_key_init = if has_composite_primary_key {
        let fields = primary_key_fields
            .iter()
            .map(|field| {
                let field_name = &field.field_name;
                quote! { #field_name, }
            })
            .collect::<Vec<_>>();
        quote! {
            let key = #key_type {
                #(#fields)*
            };
        }
    } else {
        quote! {
            let key = id;
        }
    };
    KeyTypeAndSingleQueryArgs {
        key_type,
        key_type_definition,
        single_query_argument_specs,
        single_query_args,
        single_query_key_init,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_key_condition_method(
    backend: BackendKind,
    struct_name: &syn::Ident,
    key_type: &syn::Ident,
    primary_key_fields: &[PrimaryKeyField],
    first_primary_key: &PrimaryKeyField,
    has_composite_primary_key: bool,
    pk_type_ty: &syn::Type,
) -> proc_macro2::TokenStream {
    let key_bind_from_key_tokens = if has_composite_primary_key {
        primary_key_fields
            .iter()
            .map(|field| {
                let field_name = &field.field_name;
                push_field_sql_value_tokens(
                    backend,
                    struct_name,
                    quote! { key.#field_name.clone() },
                    &field.field_type,
                    &field.meta,
                    quote! { ::graphql_orm::sqlx::Error },
                )
            })
            .collect::<Vec<_>>()
    } else {
        vec![push_field_sql_value_tokens(
            backend,
            struct_name,
            quote! { key.clone() },
            pk_type_ty,
            &first_primary_key.meta,
            quote! { ::graphql_orm::sqlx::Error },
        )]
    };
    let key_columns: Vec<&str> = primary_key_fields
        .iter()
        .map(|field| {
            field
                .meta
                .db_column
                .as_deref()
                .unwrap_or(field.rust_name.as_str())
        })
        .collect();
    let key_where_clause = backend_render_key_where_clause(backend, &key_columns);
    let key_condition_method = quote! {
        #[doc(hidden)]
        pub fn __gom_key_where_clause() -> &'static str {
            #key_where_clause
        }

        #[doc(hidden)]
        pub fn __gom_key_values(key: &#key_type) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
            let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
            #(#key_bind_from_key_tokens)*
            bind_values
        }
    };
    key_condition_method
}
