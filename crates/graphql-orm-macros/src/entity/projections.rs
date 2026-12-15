use super::metadata::{EntityMetadata, ParsedField};
use super::row_decode::generate_row_field_assignment;
use super::sql_types::{
    chrono_temporal_type, is_bool_type, is_byte_vec_type, is_string_type, is_uuid_type,
    option_inner_type, scalar_text_bind_tokens,
};
use crate::backend::{BackendKind, backend_render_identifier_path};
use crate::naming::graphql_field_name;
use quote::quote;
use syn::spanned::Spanned;

#[allow(clippy::too_many_arguments)]
pub(super) fn generate_projection_definitions(
    backend: BackendKind,
    entity: &syn::Ident,
    entity_meta: &EntityMetadata,
    fields: &[ParsedField],
    where_input: &syn::Ident,
    order_input: &syn::Ident,
    backend_marker: &proc_macro2::TokenStream,
    row_type: &proc_macro2::TokenStream,
    helper_import: &proc_macro2::TokenStream,
    visibility: &syn::Visibility,
) -> syn::Result<proc_macro2::TokenStream> {
    if entity_meta.projections.is_empty() {
        return Ok(quote! {});
    }

    let mut projection_names = std::collections::HashSet::new();
    let primary_keys = fields
        .iter()
        .filter(|field| field.meta.is_primary_key)
        .collect::<Vec<_>>();
    let primary_keys = if primary_keys.is_empty() {
        fields
            .iter()
            .filter(|field| {
                field
                    .field
                    .ident
                    .as_ref()
                    .is_some_and(|ident| ident == "id")
            })
            .collect::<Vec<_>>()
    } else {
        primary_keys
    };

    // Projection members and keys are taken from the entity’s validated named fields.
    let mut definitions = Vec::new();
    for projection in &entity_meta.projections {
        // The projection parser requires a name before adding the declaration.
        let name_literal = projection.name.as_ref().expect("validated projection name");
        let name = name_literal.value();
        let projection_name: syn::Ident = name_literal.parse().map_err(|_| {
            syn::Error::new(
                name_literal.span(),
                format!("projection name `{name}` must be a valid Rust type identifier"),
            )
        })?;
        if !projection_names.insert(name.clone()) {
            return Err(syn::Error::new(
                name_literal.span(),
                format!("duplicate projection name `{name}`"),
            ));
        }

        let mut requested = std::collections::HashSet::new();
        let mut selected = Vec::new();
        for requested_name in &projection.fields {
            if !requested.insert(requested_name.clone()) {
                return Err(syn::Error::new(
                    entity.span(),
                    format!("projection `{name}` contains duplicate field `{requested_name}`"),
                ));
            }
            let field = fields
                .iter()
                .find(|field| {
                    field
                        .field
                        .ident
                        .as_ref()
                        .is_some_and(|ident| ident == requested_name)
                })
                .ok_or_else(|| {
                    syn::Error::new(
                        entity.span(),
                        format!(
                            "projection `{name}` references unknown field `{requested_name}` on `{entity}`"
                        ),
                    )
                })?;
            if field.meta.is_relation || field.meta.skip_db {
                return Err(syn::Error::new(
                    field.field.span(),
                    format!(
                        "projection `{name}` field `{requested_name}` must be a persisted scalar field"
                    ),
                ));
            }
            selected.push(field);
        }

        let dto_fields = selected.iter().map(|selected| {
            let ident = selected.field.ident.as_ref().expect("named field");
            let ty = &selected.field.ty;
            quote! { pub #ident: #ty, }
        });
        let row_fields = selected
            .iter()
            .map(|selected| {
                let ident = selected.field.ident.as_ref().expect("named field");
                let db_column = selected
                    .meta
                    .db_column
                    .clone()
                    .unwrap_or_else(|| ident.to_string());
                generate_row_field_assignment(
                    backend,
                    entity,
                    ident,
                    &selected.field.ty,
                    &db_column,
                    &selected.meta,
                )
            })
            .collect::<syn::Result<Vec<_>>>()?;
        let selected_columns = selected
            .iter()
            .map(|selected| {
                let ident = selected.field.ident.as_ref().expect("named field");
                let db_column = selected
                    .meta
                    .db_column
                    .clone()
                    .unwrap_or_else(|| ident.to_string());
                let quoted = backend_render_identifier_path(backend, &db_column);
                if selected.meta.mssql_money {
                    format!("CAST({quoted} AS DECIMAL(19,4)) AS {quoted}")
                } else {
                    quoted
                }
            })
            .collect::<Vec<_>>();
        let selected_field_names = selected
            .iter()
            .map(|selected| {
                selected
                    .field
                    .ident
                    .as_ref()
                    .expect("named field")
                    .to_string()
            })
            .collect::<Vec<_>>();
        let debug_fields = selected.iter().map(|selected| {
            let ident = selected.field.ident.as_ref().expect("named field");
            let label = ident.to_string();
            let redact =
                selected.meta.sensitive || selected.meta.backup_policy.as_deref() == Some("redact");
            if redact {
                quote! { debug.field(#label, &"[redacted]"); }
            } else {
                quote! { debug.field(#label, &self.#ident); }
            }
        });

        let key_methods = if primary_keys.is_empty() {
            quote! {}
        } else {
            let key_arguments = primary_keys.iter().map(|key| {
                let ident = key.field.ident.as_ref().expect("named field");
                let ty = option_inner_type(&key.field.ty).unwrap_or(&key.field.ty);
                quote! { #ident: &#ty }
            });
            let key_values = primary_keys.iter().map(|key| {
                projection_lookup_sql_value(key, key.field.ident.as_ref().expect("named field"))
            });
            let transaction_key_arguments = primary_keys.iter().map(|key| {
                let ident = key.field.ident.as_ref().expect("named field");
                let ty = option_inner_type(&key.field.ty).unwrap_or(&key.field.ty);
                quote! { #ident: &#ty }
            });
            let transaction_key_values = primary_keys.iter().map(|key| {
                projection_lookup_sql_value(key, key.field.ident.as_ref().expect("named field"))
            });
            let single_id_alias = if primary_keys.len() == 1 {
                let key = primary_keys[0];
                let ty = option_inner_type(&key.field.ty).unwrap_or(&key.field.ty);
                quote! {
                    pub async fn find_by_id(
                        db: &::graphql_orm::db::Database<#backend_marker>,
                        id: &#ty,
                    ) -> ::graphql_orm::Result<::core::option::Option<Self>> {
                        Self::find_by_key(db, id).await
                    }

                    pub async fn find_by_id_in(
                        transaction: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                        id: &#ty,
                    ) -> ::graphql_orm::Result<::core::option::Option<Self>> {
                        Self::find_by_key_in(transaction, id).await
                    }
                }
            } else {
                quote! {}
            };
            quote! {
                pub async fn find_by_key(
                    db: &::graphql_orm::db::Database<#backend_marker>,
                    #(#key_arguments),*
                ) -> ::graphql_orm::Result<::core::option::Option<Self>> {
                    let values = ::std::vec![#(#key_values),*];
                    Self::query(db).__where_primary_key(values).fetch_optional_one().await
                }

                pub async fn find_by_key_in(
                    transaction: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    #(#transaction_key_arguments),*
                ) -> ::graphql_orm::Result<::core::option::Option<Self>> {
                    let values = ::std::vec![#(#transaction_key_values),*];
                    transaction.project::<Self>()
                        .__where_primary_key(values)
                        .fetch_optional_one()
                        .await
                }

                #single_id_alias
            }
        };

        let unique_methods = fields
            .iter()
            .filter(|field| {
                field.meta.unique
                    && !field.meta.is_primary_key
                    && !field.meta.is_relation
                    && !field.meta.skip_db
            })
            .enumerate()
            .map(|(unique_index, field)| {
                let ident = field.field.ident.as_ref().expect("named field");
                let method = quote::format_ident!("find_by_{}", ident);
                let transaction_method =
                    quote::format_ident!("find_by_{}_in", ident);
                let ty = option_inner_type(&field.field.ty).unwrap_or(&field.field.ty);
                let value = projection_lookup_sql_value(field, ident);
                let transaction_value = projection_lookup_sql_value(field, ident);
                quote! {
                    pub async fn #method(
                        db: &::graphql_orm::db::Database<#backend_marker>,
                        #ident: &#ty,
                    ) -> ::graphql_orm::Result<::core::option::Option<Self>> {
                        Self::query(db)
                            .__where_unique(#unique_index, #value)
                            .fetch_optional_one()
                            .await
                    }

                    pub async fn #transaction_method(
                        transaction: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                        #ident: &#ty,
                    ) -> ::graphql_orm::Result<::core::option::Option<Self>> {
                        transaction.project::<Self>()
                            .__where_unique(#unique_index, #transaction_value)
                            .fetch_optional_one()
                            .await
                    }
                }
            })
            .collect::<Vec<_>>();

        let unique_columns = fields
            .iter()
            .filter(|field| {
                field.meta.unique
                    && !field.meta.is_primary_key
                    && !field.meta.is_relation
                    && !field.meta.skip_db
            })
            .map(|field| {
                let ident = field.field.ident.as_ref().expect("named field");
                field
                    .meta
                    .db_column
                    .clone()
                    .unwrap_or_else(|| ident.to_string())
            });

        definitions.push(quote! {
            #[derive(Clone, PartialEq)]
            #visibility struct #projection_name {
                #(#dto_fields)*
            }

            impl ::std::fmt::Debug for #projection_name {
                fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                    let mut debug = formatter.debug_struct(#name);
                    #(#debug_fields)*
                    debug.finish()
                }
            }

            impl ::graphql_orm::graphql::orm::FromSqlRow<#backend_marker> for #projection_name {
                fn from_row(row: &#row_type) -> ::graphql_orm::Result<Self> {
                    #helper_import
                    ::core::result::Result::Ok(Self {
                        #(#row_fields)*
                    })
                }
            }

            impl ::graphql_orm::graphql::orm::ReadProjection<#backend_marker> for #projection_name {
                type Entity = #entity;
                type Filter = #where_input;
                type Order = #order_input;
                fn entity_type_id() -> ::core::option::Option<::std::any::TypeId> {
                    ::core::option::Option::Some(::std::any::TypeId::of::<#entity>())
                }
                const COLUMNS: &'static [&'static str] = &[#(#selected_columns),*];
                const FIELD_NAMES: &'static [&'static str] = &[#(#selected_field_names),*];
                const UNIQUE_COLUMNS: &'static [&'static str] = &[#(#unique_columns),*];
            }

            #[allow(clippy::ptr_arg)]
            impl #projection_name {
                pub fn query(
                    db: &::graphql_orm::db::Database<#backend_marker>,
                ) -> ::graphql_orm::graphql::orm::ProjectionQuery<'_, Self, #backend_marker> {
                    ::graphql_orm::graphql::orm::ProjectionQuery::new(db)
                }

                pub fn query_with_auth<'a>(
                    db: &'a ::graphql_orm::db::Database<#backend_marker>,
                    auth: ::core::option::Option<&::graphql_orm::graphql::orm::DbAuthContext>,
                ) -> ::graphql_orm::graphql::orm::ProjectionQuery<'a, Self, #backend_marker> {
                    ::graphql_orm::graphql::orm::ProjectionQuery::new(db).with_auth(auth)
                }

                #key_methods
                #(#unique_methods)*
            }
        });
    }

    Ok(quote! { #(#definitions)* })
}

/// Build derived-scalar column descriptors from parsed entity fields.
pub(crate) fn build_derived_column_infos<'a>(
    parsed_fields: &'a [ParsedField],
    backend: BackendKind,
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
) -> Vec<crate::derived_scalar::DerivedColumnInfo<'a>> {
    parsed_fields
        .iter()
        .map(|parsed| {
            let ident = parsed.field.ident.as_ref().expect("named field");
            let rust_name = ident.to_string();
            let db_column = parsed
                .meta
                .db_column
                .clone()
                .unwrap_or_else(|| rust_name.clone());
            let db_column_sql = backend_render_identifier_path(backend, &db_column);
            let graphql_name = graphql_field_name(
                &parsed.meta,
                &rust_name,
                graphql_rename_fields,
                serde_rename_all,
            );
            crate::derived_scalar::DerivedColumnInfo {
                rust_ident: ident,
                rust_name,
                db_column,
                db_column_sql,
                graphql_name,
                is_optional: option_inner_type(&parsed.field.ty).is_some(),
                kind: crate::derived_scalar::classify_column_kind(&parsed.field.ty, &parsed.meta),
                mssql_type: parsed.meta.mssql_type.clone(),
                read_policy: parsed.meta.read_policy.clone(),
                classification: parsed.meta.classification.clone(),
                non_exportable: parsed.meta.non_exportable,
                sensitive: parsed.meta.sensitive,
                graphql_readable: parsed.meta.graphql_readable() && !parsed.meta.graphql_skip,
                is_relation: parsed.meta.is_relation,
                skip_db: parsed.meta.skip_db,
                transform_read: parsed.meta.transform_read.is_some(),
            }
        })
        .collect()
}

pub(super) fn projection_lookup_sql_value(
    field: &ParsedField,
    argument: &syn::Ident,
) -> proc_macro2::TokenStream {
    let ty = option_inner_type(&field.field.ty).unwrap_or(&field.field.ty);
    let value = if field.meta.enum_text
        || field.meta.time_offset_datetime
        || chrono_temporal_type(ty).is_some()
        || field.meta.is_date_field
        || (is_string_type(ty) && field.meta.filterable.as_deref() == Some("date"))
    {
        scalar_text_bind_tokens(ty, &field.meta, quote! { #argument })
    } else if is_byte_vec_type(ty) {
        quote! { ::graphql_orm::graphql::orm::SqlValue::Bytes(#argument.clone()) }
    } else if is_uuid_type(ty) {
        quote! { ::graphql_orm::graphql::orm::SqlValue::Uuid(*#argument) }
    } else if is_bool_type(ty) {
        quote! { ::graphql_orm::graphql::orm::SqlValue::Bool(*#argument) }
    } else {
        let type_name = quote! { #ty }.to_string().replace(' ', "");
        match type_name.as_str() {
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
                quote! { ::graphql_orm::graphql::orm::SqlValue::Int(*#argument as i64) }
            }
            "f32" | "f64" => {
                quote! { ::graphql_orm::graphql::orm::SqlValue::Float(*#argument as f64) }
            }
            "String" => {
                quote! { ::graphql_orm::graphql::orm::SqlValue::String(#argument.clone()) }
            }
            _ => quote! {
                ::graphql_orm::graphql::orm::SqlValue::String(#argument.to_string())
            },
        }
    };
    match &field.meta.mssql_type {
        Some(sql_type) => quote! { (#value).with_mssql_type(#sql_type) },
        None => value,
    }
}
