use crate::backend::BackendKind;
use crate::entity::{
    FieldMetadata, decimal_definition_tokens, is_bool_type, is_byte_vec_type, is_option_type,
    is_uuid_type, is_vec_type, option_inner_type, scalar_text_bind_tokens,
    spatial_geometry_type_tokens, type_path_last_ident,
};
use quote::quote;

pub(super) fn is_unsigned_integer_type(field_type: &syn::Type) -> bool {
    let scalar_type = option_inner_type(field_type).unwrap_or(field_type);
    type_path_last_ident(scalar_type).is_some_and(|ident| {
        matches!(
            ident.to_string().as_str(),
            "u8" | "u16" | "u32" | "u64" | "usize"
        )
    })
}

pub(super) fn graphql_input_checks(
    checks: &[proc_macro2::TokenStream],
) -> proc_macro2::TokenStream {
    if checks.is_empty() {
        return quote! {};
    }
    quote! {
        (|| -> ::graphql_orm::Result<()> {
            #(#checks)*
            ::std::result::Result::Ok(())
        })().map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
    }
}

// Compare temporal identity at the declared physical type using a
// `MutationContext`. Text identity retains exact Rust equality.
pub(super) fn mssql_temporal_identity_mismatch_on_tx(
    sql_type: Option<&str>,
    tx: proc_macro2::TokenStream,
    stored: proc_macro2::TokenStream,
    expected: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let Some(sql_type) =
        sql_type.filter(|sql_type| crate::entity::is_mssql_temporal_type(sql_type))
    else {
        return quote! { #stored != #expected };
    };
    quote! {
        ::graphql_orm::__private::write_pipeline::__mssql_temporal_identity_mismatch(
            #tx,
            #sql_type,
            ::std::convert::AsRef::<str>::as_ref(&#stored),
            ::std::convert::AsRef::<str>::as_ref(&#expected),
        ).await?
    }
}

// Compare temporal identity at the declared physical type using a
// `NestedCreateWriteContext`. Text identity retains exact Rust equality.
pub(super) fn mssql_temporal_identity_mismatch_on_nested_tx(
    sql_type: Option<&str>,
    tx: proc_macro2::TokenStream,
    stored: proc_macro2::TokenStream,
    expected: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let Some(sql_type) =
        sql_type.filter(|sql_type| crate::entity::is_mssql_temporal_type(sql_type))
    else {
        return quote! { #stored != #expected };
    };
    quote! {
        #tx.__mssql_temporal_identity_mismatch(
            #sql_type,
            ::std::convert::AsRef::<str>::as_ref(&#stored),
            ::std::convert::AsRef::<str>::as_ref(&#expected),
        ).await?
    }
}

pub(super) fn integer_bind_tokens(
    backend: BackendKind,
    field_type: &syn::Type,
    meta: &FieldMetadata,
    value: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    if backend == BackendKind::Mssql && is_unsigned_integer_type(field_type) {
        let sql_type = meta.mssql_type.as_deref().unwrap_or("");
        quote! { ::graphql_orm::graphql::orm::SqlValue::mssql_unsigned((#value) as u64, #sql_type) }
    } else {
        quote! { ::graphql_orm::graphql::orm::SqlValue::Int((#value) as i64) }
    }
}

pub(super) fn scalar_null_bind_tokens(meta: &FieldMetadata) -> proc_macro2::TokenStream {
    if meta.time_offset_datetime {
        quote! { ::graphql_orm::graphql::orm::SqlValue::OffsetDateTimeNull }
    } else {
        quote! { ::graphql_orm::graphql::orm::SqlValue::StringNull }
    }
}

pub(super) fn push_field_sql_value_tokens(
    backend: BackendKind,
    struct_name: &syn::Ident,
    field_access: proc_macro2::TokenStream,
    field_type: &syn::Type,
    meta: &FieldMetadata,
    error_ty: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let push = if meta.decimal.is_some() {
        let definition = decimal_definition_tokens(meta);
        if is_option_type(field_type) {
            quote! {
                match #field_access {
                    ::std::option::Option::Some(value) => bind_values.push(
                        ::graphql_orm::graphql::orm::decimal_sql_value::<#error_ty>(value, #definition)?
                    ),
                    ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::DecimalNull(#definition)),
                }
            }
        } else {
            quote! {
                bind_values.push(
                    ::graphql_orm::graphql::orm::decimal_sql_value::<#error_ty>(#field_access, #definition)?
                );
            }
        }
    } else if let Some(spatial) = &meta.spatial {
        if backend == BackendKind::Sqlite {
            let geometry_type = spatial_geometry_type_tokens(
                &spatial.geometry_type,
                proc_macro2::Span::call_site(),
            )
            // parse_field_metadata checked the geometry type when constructing the metadata.
            .expect("spatial metadata was already validated");
            let srid = spatial.srid;
            if is_option_type(field_type) {
                quote! {
                    match &#field_access {
                        ::std::option::Option::Some(value) => bind_values.push(
                            ::graphql_orm::graphql::orm::spatial::canonical_geojson_sql_value(
                                value,
                                ::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid),
                            )
                            .map_err(<#error_ty as ::graphql_orm::graphql::orm::OrmResultError>::from_sqlx_error)?
                        ),
                        ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                    }
                }
            } else {
                quote! {
                    bind_values.push(
                        ::graphql_orm::graphql::orm::spatial::canonical_geojson_sql_value(
                            &#field_access,
                            ::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid),
                        )
                        .map_err(<#error_ty as ::graphql_orm::graphql::orm::OrmResultError>::from_sqlx_error)?
                    );
                }
            }
        } else if is_option_type(field_type) {
            quote! {
                match &#field_access {
                    ::std::option::Option::Some(value) => bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, #error_ty>(value)?),
                    ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                }
            }
        } else {
            quote! {
                bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, #error_ty>(&#field_access)?);
            }
        }
    } else if meta.is_boolean_field || is_bool_type(field_type) {
        if is_option_type(field_type) {
            quote! {
                match #field_access {
                    ::std::option::Option::Some(value) => bind_values.push(#struct_name::__gom_bool_sql_value(value)),
                    ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::BoolNull),
                }
            }
        } else {
            quote! {
                bind_values.push(#struct_name::__gom_bool_sql_value(#field_access));
            }
        }
    } else if meta.is_json_field || (is_vec_type(field_type) && !is_byte_vec_type(field_type)) {
        if is_option_type(field_type) {
            quote! {
                match &#field_access {
                    ::std::option::Option::Some(value) => bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, #error_ty>(value)?),
                    ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                }
            }
        } else {
            quote! {
                bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, #error_ty>(&#field_access)?);
            }
        }
    } else if is_uuid_type(field_type) {
        if is_option_type(field_type) {
            quote! {
                match #field_access {
                    ::std::option::Option::Some(value) => bind_values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(value)),
                    ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::UuidNull),
                }
            }
        } else {
            quote! {
                bind_values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(#field_access));
            }
        }
    } else if option_inner_type(field_type)
        .and_then(type_path_last_ident)
        .is_some_and(|ident| {
            matches!(
                ident.to_string().as_str(),
                "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
            )
        })
    {
        let integer_bind = integer_bind_tokens(backend, field_type, meta, quote! { value });
        quote! {
            match #field_access {
                ::std::option::Option::Some(value) => bind_values.push(#integer_bind),
                ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::IntNull),
            }
        }
    } else if option_inner_type(field_type)
        .and_then(type_path_last_ident)
        .is_some_and(|ident| matches!(ident.to_string().as_str(), "f32" | "f64"))
    {
        quote! {
            match #field_access {
                ::std::option::Option::Some(value) => bind_values.push(::graphql_orm::graphql::orm::SqlValue::Float(value.into())),
                ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::FloatNull),
            }
        }
    } else if type_path_last_ident(field_type).is_some_and(|ident| {
        matches!(
            ident.to_string().as_str(),
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
        )
    }) {
        let integer_bind = integer_bind_tokens(backend, field_type, meta, quote! { #field_access });
        quote! {
            bind_values.push(#integer_bind);
        }
    } else if type_path_last_ident(field_type)
        .is_some_and(|ident| matches!(ident.to_string().as_str(), "f32" | "f64"))
    {
        quote! {
            bind_values.push(::graphql_orm::graphql::orm::SqlValue::Float((#field_access).into()));
        }
    } else if is_byte_vec_type(field_type) {
        quote! {
            bind_values.push(::graphql_orm::graphql::orm::SqlValue::Bytes((#field_access).clone()));
        }
    } else if is_option_type(field_type)
        && option_inner_type(field_type).is_some_and(is_byte_vec_type)
    {
        quote! {
            match &#field_access {
                ::std::option::Option::Some(value) => bind_values.push(::graphql_orm::graphql::orm::SqlValue::Bytes(value.clone())),
                ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::BytesNull),
            }
        }
    } else if is_option_type(field_type) {
        let value_expr = scalar_text_bind_tokens(field_type, meta, quote! { value });
        let null_expr = scalar_null_bind_tokens(meta);

        quote! {
            match &#field_access {
                ::std::option::Option::Some(value) => bind_values.push(#value_expr),
                ::std::option::Option::None => bind_values.push(#null_expr),
            }
        }
    } else {
        let value_expr = scalar_text_bind_tokens(field_type, meta, quote! { &(#field_access) });

        quote! {
            bind_values.push(#value_expr);
        }
    };
    match &meta.mssql_type {
        Some(sql_type) => quote! {{
            #push
            // Each successful generated bind above pushes exactly one value.
            let value = bind_values.pop().expect("one generated field bind");
            bind_values.push(value.with_mssql_write_type(#sql_type));
        }},
        None => push,
    }
}

/// Whether a token stream contains the `?` operator at any depth.
pub(super) fn contains_question_mark(tokens: proc_macro2::TokenStream) -> bool {
    tokens.into_iter().any(|token| match token {
        proc_macro2::TokenTree::Punct(punct) => punct.as_char() == '?',
        proc_macro2::TokenTree::Group(group) => contains_question_mark(group.stream()),
        _ => false,
    })
}

/// The first of `names` that occurs as a free-standing identifier at any depth.
///
/// A name that directly follows a `.` is a field or method name (`input.db`,
/// a field the entity itself declares) and is not reported, unless it is listed
/// in `also_after_dot` (`.await`). Raw identifiers (`r#return`) never match.
pub(super) fn first_identifier_in(
    tokens: proc_macro2::TokenStream,
    names: &[&'static str],
    also_after_dot: &[&'static str],
) -> Option<&'static str> {
    let mut after_dot = false;
    for token in tokens {
        let follows_dot = std::mem::replace(
            &mut after_dot,
            matches!(&token, proc_macro2::TokenTree::Punct(punct) if punct.as_char() == '.'),
        );
        let found = match token {
            proc_macro2::TokenTree::Ident(ident) => names
                .iter()
                .copied()
                .find(|name| ident == name)
                .filter(|name| !follows_dot || also_after_dot.contains(name)),
            proc_macro2::TokenTree::Group(group) => {
                first_identifier_in(group.stream(), names, also_after_dot)
            }
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// The per-field UPDATE assignment lists are emitted into a synchronous helper
/// that every update path calls after its field write checks. A list entry
/// that awaits, returns, or reaches for the resolver context or the database
/// is a policy call in the wrong list: moved into the helper it would be
/// skipped or reordered, so it is refused here.
pub(super) fn ensure_pure_update_assignments(
    list_name: &str,
    list: &[proc_macro2::TokenStream],
    span: proc_macro2::Span,
) -> syn::Result<()> {
    for tokens in list {
        if let Some(found) = first_identifier_in(
            tokens.clone(),
            &["await", "return", "ctx", "db"],
            &["await"],
        ) {
            return Err(syn::Error::new(
                span,
                format!(
                    "graphql-orm-macros internal error: `{list_name}` contains `{found}`. \
                     The per-field UPDATE assignment lists must be pure and synchronous, \
                     because they are emitted once into `__gom_push_update_assignments` \
                     and run after the field write checks. Put field policy calls in the \
                     inline policy lists instead: `update_policy_checks`, \
                     `update_runtime_policy_checks`, or the repository field checks \
                     (`authorize_repository_update_fields`)."
                ),
            ));
        }
    }
    Ok(())
}

pub(super) fn capture_client_supplied(
    fields: &[proc_macro2::TokenStream],
    input: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    quote! {
        let __gom_client_supplied: ::std::collections::HashSet<&'static str> = {
            let input = &#input;
            let fields: &[::std::option::Option<&'static str>] = &[#(#fields),*];
            fields.iter().flatten().copied().collect()
        };
    }
}
