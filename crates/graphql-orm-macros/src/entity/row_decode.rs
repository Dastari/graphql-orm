use super::helpers::maybe_wrap_read_transform;
use super::metadata::FieldMetadata;
use super::sql_types::{
    chrono_temporal_type, decimal_definition_tokens, is_byte_vec_type, is_option_type,
    is_string_type, option_inner_type, type_path_last_ident,
};
use crate::backend::BackendKind;
use quote::quote;

// Wide unsigned integers are valid relation members, but not public cursor
// values. Only attest to them when the signed SQL representation is exact.
fn private_delete_value(ty: &syn::Type) -> Option<proc_macro2::TokenStream> {
    let inner = option_inner_type(ty);
    if !type_path_last_ident(inner.unwrap_or(ty))
        .is_some_and(|name| name == "u64" || name == "usize")
    {
        return crate::operations::runtime_keyset_value(ty, &FieldMetadata::default());
    }

    let checked = quote! {{
        let ::core::result::Result::Ok(integer) =
            <::core::primitive::i64 as ::core::convert::TryFrom<_>>::try_from(*value)
        else {
            return false;
        };
        ::graphql_orm::graphql::pagination::KeysetValue::Int(integer)
    }};
    Some(if inner.is_some() {
        quote! {
            match value.as_ref() {
                ::core::option::Option::Some(value) => #checked,
                ::core::option::Option::None => ::graphql_orm::graphql::pagination::KeysetValue::Null,
            }
        }
    } else {
        checked
    })
}

// Check the original cells while we still hold the driver's row. Like a
// keyset cursor, a deleted tuple must compare exactly when rebound. Never
// substitute a sort shadow or keep a second, raw copy in the witness.
pub(super) fn private_delete_check(
    backend: BackendKind,
    fields: &[super::metadata::ParsedField],
    explicit_pk: bool,
) -> proc_macro2::TokenStream {
    let marker = crate::backend::backend_marker_tokens(backend);
    let row_type = crate::backend::backend_row_type_tokens(backend);
    let mut members = std::collections::HashSet::new();
    for relation in fields
        .iter()
        .map(|f| &f.meta)
        .filter(|m| !m.relation_hidden_source_keys.is_empty())
    {
        members.extend(
            relation
                .relation_from_fields
                .as_deref()
                .unwrap_or(relation.relation_from.as_slice()),
        );
        if let Some(condition) = &relation.relation_source_condition {
            members.insert(&condition.member);
        }
    }
    let checks = fields.iter().filter_map(|f| {
        let ident = f.field.ident.as_ref()?;
        let rust = ident.to_string();
        if !(f.meta.is_primary_key || !explicit_pk && rust == "id" || members.contains(&rust)) {
            return None;
        }
        let column = crate::backend::identifier_part_name(
            backend,
            f.meta.db_column.as_deref().unwrap_or(&rust),
        );
        let Some(decoded) = private_delete_value(&f.field.ty) else {
            return Some(quote! { false });
        };
        Some(quote! {{
            let value = &self.#ident;
            <#marker as ::graphql_orm::graphql::orm::OrmBackend>::stored_keyset_value(
                row, #column, &(#decoded)
            ).is_none()
        }})
    });
    quote! {
        fn __gom_delete_storage_matches(&self, row: &#row_type) -> bool {
            true #(&& #checks)*
        }
    }
}

// ============================================================================
// Row Field Assignment Generation
// ============================================================================

pub(super) fn generate_row_field_assignment(
    backend: BackendKind,
    entity_name: &syn::Ident,
    field_name: &syn::Ident,
    field_type: &syn::Type,
    db_col: &str,
    meta: &FieldMetadata,
) -> syn::Result<proc_macro2::TokenStream> {
    let db_col = crate::backend::identifier_part_name(backend, db_col);
    let db_col = db_col.as_str();
    if meta.enum_text {
        let decode = if is_option_type(field_type) {
            quote! { __enum_text_optional }
        } else {
            quote! { __enum_text_required }
        };
        let entity = entity_name.to_string();
        let field = field_name.to_string();
        return Ok(quote! {
            #field_name: ::graphql_orm::graphql::orm::#decode(
                row.try_get(#db_col)?, #db_col, #entity, #field,
            )?,
        });
    }
    let inner = option_inner_type(field_type).unwrap_or(field_type);
    let sqlite_chrono_timestamp = backend == BackendKind::Sqlite
        && !meta.is_json_field
        && chrono_temporal_type(inner).is_some()
        && type_path_last_ident(inner).is_some_and(|name| name == "DateTime");
    if meta.time_offset_datetime || sqlite_chrono_timestamp {
        let decoded = if sqlite_chrono_timestamp {
            quote! { ::graphql_orm::graphql::orm::sqlite_chrono_datetime(row, #db_col)? }
        } else if backend == BackendKind::Postgres {
            quote! { ::graphql_orm::graphql::orm::postgres_offset_datetime(row, #db_col)? }
        } else {
            quote! {
                ::graphql_orm::graphql::orm::validate_decoded_offset_datetime(
                    row.try_get(#db_col)?, #db_col,
                )?
            }
        };
        let value = if is_option_type(field_type) {
            decoded
        } else {
            quote! { #decoded.ok_or_else(|| ::graphql_orm::sqlx::Error::ColumnDecode {
                index: #db_col.to_string(),
                source: ::std::boxed::Box::new(::graphql_orm::sqlx::error::UnexpectedNullError),
            })? }
        };
        return Ok(quote! { #field_name: #value, });
    }

    if backend == BackendKind::Mssql
        && (chrono_temporal_type(inner).is_some() || (meta.is_date_field && is_string_type(inner)))
    {
        return Ok(quote! { #field_name: row.try_get(#db_col)?, });
    }

    let required_get = |col: &str| {
        if backend == BackendKind::Sqlite {
            quote! { ::graphql_orm::graphql::orm::sqlite_try_get_required(row, #col)? }
        } else {
            quote! { row.try_get(#col)? }
        }
    };
    let required_string = if backend == BackendKind::Sqlite {
        quote! { ::graphql_orm::graphql::orm::sqlite_try_get_required::<::std::string::String>(row, #db_col)? }
    } else {
        quote! { row.try_get::<::std::string::String, _>(#db_col)? }
    };

    let bool_expr = if backend == BackendKind::Postgres || backend == BackendKind::Mssql {
        quote! { row.try_get::<bool, _>(#db_col)? }
    } else {
        quote! {{
            let i: i32 = ::graphql_orm::graphql::orm::sqlite_try_get_required(row, #db_col)?;
            int_to_bool(i)
        }}
    };
    let uuid_expr = if backend == BackendKind::Postgres || backend == BackendKind::Mssql {
        quote! { row.try_get(#db_col)? }
    } else {
        quote! {{
            let s: ::std::string::String = #required_string;
            str_to_uuid(&s).map_err(|e| ::graphql_orm::sqlx::Error::Decode(e.into()))?
        }}
    };
    let datetime_expr = if backend == BackendKind::Postgres {
        quote! { row.try_get(#db_col)? }
    } else {
        quote! {{
            let s: ::std::string::String = #required_string;
            str_to_datetime(&s).map_err(|e| ::graphql_orm::sqlx::Error::Decode(e.into()))?
        }}
    };
    // Handle special field types
    if meta.is_date_field {
        return Ok(quote! {
            #field_name: {
                let s: ::core::option::Option<::std::string::String> = row.try_get(#db_col)?;
                s.and_then(|s| str_to_datetime(&s).ok())
            },
        });
    }
    if meta.is_boolean_field {
        return Ok(quote! {
            #field_name: #bool_expr,
        });
    }
    if meta.decimal.is_some() {
        if let Some(inner_type) = option_inner_type(field_type) {
            return generate_option_row_field_assignment(
                backend, field_name, inner_type, db_col, meta,
            );
        }
        let definition = decimal_definition_tokens(meta);
        let value = match backend {
            BackendKind::Sqlite => quote! {{
                let value: i64 = ::graphql_orm::graphql::orm::sqlite_try_get_required(row, #db_col)?;
                #definition.from_scaled_i64(value)
            }},
            BackendKind::Postgres => quote! { row.try_get(#db_col)? },
            BackendKind::Mssql if meta.mssql_money => quote! {{
                let value: ::graphql_orm::rust_decimal::Decimal = row.try_get(#db_col)?;
                #definition.normalize(value).map_err(|error| ::graphql_orm::sqlx::Error::ColumnDecode {
                    index: #db_col.to_string(),
                    source: ::std::boxed::Box::new(error),
                })?
            }},
            BackendKind::Mssql => quote! { row.try_get(#db_col)? },
        };
        return Ok(quote! { #field_name: #value, });
    }

    if meta.spatial.is_some() {
        if is_option_type(field_type) {
            return Ok(quote! {
                #field_name: {
                    let s: ::core::option::Option<::std::string::String> = row.try_get(#db_col)?;
                    s.map(|value| ::graphql_orm::serde_json::from_str::<::graphql_orm::serde_json::Value>(&value))
                        .transpose()
                        .map_err(|e| ::graphql_orm::sqlx::Error::Decode(e.into()))?
                },
            });
        }
        return Ok(quote! {
            #field_name: {
                let s: ::std::string::String = #required_string;
                ::graphql_orm::serde_json::from_str::<::graphql_orm::serde_json::Value>(&s)
                    .map_err(|e| ::graphql_orm::sqlx::Error::Decode(e.into()))?
            },
        });
    }

    if meta.is_json_field && !is_option_type(field_type) {
        let json_expr = if backend == BackendKind::Postgres {
            quote! {{
                let value: ::graphql_orm::sqlx::types::Json<::graphql_orm::serde_json::Value> =
                    row.try_get(#db_col)?;
                json_from_value(value.0)?
            }}
        } else {
            quote! {{
                let s: ::std::string::String = #required_string;
                json_from_str(&s)?
            }}
        };
        return Ok(quote! {
            #field_name: #json_expr,
        });
    }

    // Check type and generate appropriate code
    if let syn::Type::Path(type_path) = field_type
        && let Some(segment) = type_path.path.segments.last()
    {
        let type_name = segment.ident.to_string();

        match type_name.as_str() {
            "String" => {
                let raw_expr = required_string;
                let expr = maybe_wrap_read_transform(raw_expr, &meta.transform_read);
                return Ok(quote! {
                    #field_name: #expr,
                });
            }
            "i32" | "i64" => {
                let expr = required_get(db_col);
                return Ok(quote! {
                    #field_name: #expr,
                });
            }
            "f32" | "f64" => {
                let expr = required_get(db_col);
                return Ok(quote! {
                    #field_name: #expr,
                });
            }
            "Decimal" => {
                return Err(syn::Error::new_spanned(
                    field_type,
                    "Decimal fields require decimal metadata",
                ));
            }
            "bool" => {
                return Ok(quote! {
                    #field_name: #bool_expr,
                });
            }
            "Uuid" => {
                return Ok(quote! {
                    #field_name: #uuid_expr,
                });
            }
            "Option" => {
                if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
                    && let Some(syn::GenericArgument::Type(inner_type)) = args.args.first()
                {
                    return generate_option_row_field_assignment(
                        backend, field_name, inner_type, db_col, meta,
                    );
                }
            }
            "Vec" => {
                if is_byte_vec_type(field_type) {
                    let expr = required_get(db_col);
                    return Ok(quote! {
                        #field_name: #expr,
                    });
                }
                // JSON array field
                return Ok(quote! {
                    #field_name: {
                        let s: ::std::string::String = #required_string;
                        json_to_vec(&s)
                    },
                });
            }
            "DateTime" => {
                return Ok(quote! {
                    #field_name: #datetime_expr,
                });
            }
            _ => {}
        }
    }

    // Default: try direct get
    let expr = required_get(db_col);
    Ok(quote! {
        #field_name: #expr,
    })
}

fn generate_option_row_field_assignment(
    backend: BackendKind,
    field_name: &syn::Ident,
    inner_type: &syn::Type,
    db_col: &str,
    meta: &FieldMetadata,
) -> syn::Result<proc_macro2::TokenStream> {
    let optional_bool_expr = if backend == BackendKind::Postgres || backend == BackendKind::Mssql {
        quote! { row.try_get(#db_col)? }
    } else {
        quote! {{
            let i: ::core::option::Option<i32> = row.try_get(#db_col)?;
            i.map(int_to_bool)
        }}
    };
    let optional_uuid_expr = if backend == BackendKind::Postgres || backend == BackendKind::Mssql {
        quote! { row.try_get(#db_col)? }
    } else {
        quote! {{
            let s: ::core::option::Option<::std::string::String> = row.try_get(#db_col)?;
            s.map(|s| str_to_uuid(&s))
                .transpose()
                .map_err(|e| ::graphql_orm::sqlx::Error::Decode(e.into()))?
        }}
    };
    let optional_datetime_expr = if backend == BackendKind::Postgres {
        quote! { row.try_get(#db_col)? }
    } else {
        quote! {{
            let s: ::core::option::Option<::std::string::String> = row.try_get(#db_col)?;
            s.map(|s| str_to_datetime(&s))
                .transpose()
                .map_err(|e| ::graphql_orm::sqlx::Error::Decode(e.into()))?
        }}
    };
    if meta.decimal.is_some() {
        let definition = decimal_definition_tokens(meta);
        let value = match backend {
            BackendKind::Sqlite => quote! {{
                let value: ::core::option::Option<i64> = row.try_get(#db_col)?;
                value.map(|value| #definition.from_scaled_i64(value))
            }},
            BackendKind::Postgres => quote! { row.try_get(#db_col)? },
            BackendKind::Mssql if meta.mssql_money => quote! {{
                let value: ::core::option::Option<::graphql_orm::rust_decimal::Decimal> = row.try_get(#db_col)?;
                value.map(|value| #definition.normalize(value))
                    .transpose()
                    .map_err(|error| ::graphql_orm::sqlx::Error::ColumnDecode {
                        index: #db_col.to_string(),
                        source: ::std::boxed::Box::new(error),
                    })?
            }},
            BackendKind::Mssql => quote! { row.try_get(#db_col)? },
        };
        return Ok(quote! { #field_name: #value, });
    }
    if let syn::Type::Path(inner_path) = inner_type
        && let Some(segment) = inner_path.path.segments.last()
    {
        let inner_name = segment.ident.to_string();

        if meta.is_json_field {
            let json_expr = if backend == BackendKind::Postgres {
                quote! {{
                    let value: ::core::option::Option<::graphql_orm::sqlx::types::Json<::graphql_orm::serde_json::Value>> =
                        row.try_get(#db_col)?;
                    value.map(|json| json_from_value(json.0)).transpose()?
                }}
            } else {
                quote! {{
                    let s: ::core::option::Option<::std::string::String> = row.try_get(#db_col)?;
                    match s.as_deref() {
                        ::core::option::Option::Some("") | ::core::option::Option::None => ::core::option::Option::None,
                        ::core::option::Option::Some(value) => ::core::option::Option::Some(json_from_str(value)?),
                    }
                }}
            };
            return Ok(quote! {
                #field_name: #json_expr,
            });
        }

        match inner_name.as_str() {
            "String" => {
                if let Some(transform_read) = &meta.transform_read {
                    let transform_path: syn::Path = syn::parse_str(transform_read)
                        .unwrap_or_else(|_| syn::parse_quote!(unknown_transform));
                    return Ok(quote! {
                        #field_name: {
                            let v: ::core::option::Option<::std::string::String> = row.try_get(#db_col)?;
                            v.map(|s| #transform_path(s))
                        },
                    });
                }
                return Ok(quote! {
                    #field_name: row.try_get(#db_col)?,
                });
            }
            "i32" | "i64" => {
                return Ok(quote! {
                    #field_name: row.try_get(#db_col)?,
                });
            }
            "f32" | "f64" => {
                return Ok(quote! {
                    #field_name: row.try_get(#db_col)?,
                });
            }
            "bool" => {
                return Ok(quote! {
                    #field_name: #optional_bool_expr,
                });
            }
            "Uuid" => {
                return Ok(quote! {
                    #field_name: #optional_uuid_expr,
                });
            }
            "DateTime" => {
                return Ok(quote! {
                    #field_name: #optional_datetime_expr,
                });
            }
            "Vec" => {
                if is_byte_vec_type(inner_type) {
                    return Ok(quote! {
                        #field_name: row.try_get(#db_col)?,
                    });
                }
                return Ok(quote! {
                    #field_name: {
                        let s: ::core::option::Option<::std::string::String> = row.try_get(#db_col)?;
                        s.map(|s| json_to_vec(&s))
                    },
                });
            }
            _ => {}
        }
    }

    Ok(quote! {
        #field_name: row.try_get(#db_col)?,
    })
}
