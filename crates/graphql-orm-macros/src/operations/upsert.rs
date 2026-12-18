use super::primary_key::{create_input_visibility, resolve_schema_column_name};
use super::sql_binds::push_field_sql_value_tokens;
use crate::backend::{
    BackendKind, StaticRowLockMode, backend_render_key_where_clause, backend_render_upsert_sql,
    backend_row_lock_clauses,
};
use crate::entity::{FieldMetadata, is_option_type, is_text_column, parse_field_metadata};
use quote::quote;
use std::collections::HashMap;
use syn::{DeriveInput, Field};

#[derive(Clone)]
pub(super) struct ResolvedUpsertField {
    pub(super) field_name: syn::Ident,
    pub(super) field_type: syn::Type,
    pub(super) meta: FieldMetadata,
    pub(super) rust_name: String,
    pub(super) db_column: String,
    pub(super) graphql_create_visible: bool,
    /// The SQL Server upsert compares the stored key with the bind, because the
    /// column may have another collation than the database.
    pub(super) compares_bind: bool,
}

pub(super) struct ResolvedUpsertConfig {
    pub(super) fields: Vec<ResolvedUpsertField>,
}

pub(super) fn resolve_upsert_config(
    struct_name: &syn::Ident,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    entity_meta: &crate::entity::EntityMetadata,
    backend: BackendKind,
    auto_generated_pk: bool,
) -> syn::Result<Option<ResolvedUpsertConfig>> {
    let Some(target) = &entity_meta.upsert else {
        return Ok(None);
    };

    if backend == BackendKind::Mssql
        && entity_meta.schema_policy.as_deref() != Some("external_writable")
    {
        return Err(syn::Error::new(
            struct_name.span(),
            "graphql-orm upsert is only supported for sqlite and postgres in v1",
        ));
    }

    #[allow(unreachable_code)]
    {
        let mut field_columns = HashMap::new();
        let mut resolved_fields = Vec::new();

        for field in fields {
            // The caller has already restricted fields to syn::Fields::Named.
            let field_name = field.ident.clone().expect("named field");
            let meta = parse_field_metadata(field)?;
            let rust_name = field_name.to_string();
            let db_column = meta.db_column.clone().unwrap_or_else(|| rust_name.clone());
            field_columns.insert(rust_name.clone(), db_column.clone());
            field_columns.insert(db_column.clone(), db_column.clone());
            let compares_bind = backend == BackendKind::Mssql
                && (meta.enum_text
                    || (entity_meta.exact_string_filters && is_text_column(&field.ty, &meta)));
            resolved_fields.push(ResolvedUpsertField {
                field_name,
                field_type: field.ty.clone(),
                meta,
                rust_name,
                db_column,
                graphql_create_visible: false,
                compares_bind,
            });
        }

        for field in &mut resolved_fields {
            field.graphql_create_visible =
                create_input_visibility(&field.meta, &field.rust_name, auto_generated_pk);
        }

        let mut target_fields = Vec::new();
        for requested in &target.columns {
            let resolved = resolved_fields
                .iter()
                .find(|field| field.rust_name == *requested)
                .or_else(|| {
                    resolved_fields
                        .iter()
                        .find(|field| field.db_column == *requested)
                })
                .ok_or_else(|| {
                    syn::Error::new(
                        target.span,
                        format!(
                            "graphql_entity upsert target '{}' does not match any persisted field",
                            requested
                        ),
                    )
                })?;

            if resolved.meta.is_relation || resolved.meta.skip_db {
                return Err(syn::Error::new(
                    target.span,
                    format!(
                        "graphql_entity upsert target '{}' must reference a persisted scalar field",
                        requested
                    ),
                ));
            }

            target_fields.push(resolved.clone());
        }

        // The whole primary key (every column, in order) is a unique target;
        // without `#[primary_key]`, the implicit `id` field's column is.
        let mut primary_key = resolved_fields
            .iter()
            .filter(|field| field.meta.is_primary_key)
            .map(|field| field.db_column.clone())
            .collect::<Vec<_>>();
        if primary_key.is_empty() {
            primary_key.push(
                resolved_fields
                    .iter()
                    .find(|field| {
                        field.rust_name == "id" && !field.meta.is_relation && !field.meta.skip_db
                    })
                    .map_or_else(|| "id".to_string(), |field| field.db_column.clone()),
            );
        }
        let target_columns = target_fields
            .iter()
            .map(|field| field.db_column.clone())
            .collect::<Vec<_>>();

        let mut unique_targets = vec![primary_key];
        unique_targets.extend(
            resolved_fields
                .iter()
                .filter(|field| field.meta.unique)
                .map(|field| vec![field.db_column.clone()]),
        );
        unique_targets.extend(entity_meta.unique_composite.iter().map(|columns| {
            columns
                .iter()
                .map(|column| resolve_schema_column_name(column, &field_columns))
                .collect::<Vec<_>>()
        }));
        unique_targets.extend(entity_meta.indexes.iter().filter(|index| index.unique).map(
            |index| {
                index
                    .columns
                    .iter()
                    .map(|column| resolve_schema_column_name(column, &field_columns))
                    .collect::<Vec<_>>()
            },
        ));

        if !unique_targets.contains(&target_columns) {
            return Err(syn::Error::new(
                target.span,
                format!(
                    "graphql_entity upsert target '{}' must match a unique field, primary key, unique_index, or unique_composite declaration",
                    target.columns.join(", ")
                ),
            ));
        }

        Ok(Some(ResolvedUpsertConfig {
            fields: target_fields,
        }))
    }
}

/// Where an entity takes part in a generated nested create (#893): its own
/// `nested_create_keys`, or a relation declaring `nested_create`. Read from
/// the raw attribute tokens, so the combination with a principal-bound key is
/// refused whichever derive learns the options first.
pub(super) fn nested_create_participation(input: &DeriveInput) -> Option<proc_macro2::Span> {
    fn names(tokens: proc_macro2::TokenStream, wanted: &str) -> Option<proc_macro2::Span> {
        tokens.into_iter().find_map(|token| match token {
            proc_macro2::TokenTree::Ident(ident) if ident == wanted => Some(ident.span()),
            proc_macro2::TokenTree::Group(group) => names(group.stream(), wanted),
            _ => None,
        })
    }
    let list = |attr: &syn::Attribute, attribute: &str| match &attr.meta {
        // `cfg_attr` is expanded before derives run.
        syn::Meta::List(list) if list.path.is_ident(attribute) => Some(list.tokens.clone()),
        _ => None,
    };
    input
        .attrs
        .iter()
        .find_map(|attr| names(list(attr, "graphql_entity")?, "nested_create_keys"))
        .or_else(|| {
            let syn::Data::Struct(data) = &input.data else {
                return None;
            };
            data.fields.iter().find_map(|field| {
                field
                    .attrs
                    .iter()
                    .find_map(|attr| names(list(attr, "relation")?, "nested_create"))
            })
        })
}

/// A principal-bound conflict-key member of the generated GraphQL upsert.
pub(super) struct ResolvedUpsertBoundKey {
    pub(super) field_name: syn::Ident,
    pub(super) binding: syn::Type,
    pub(super) db_column: String,
    pub(super) mssql_type: Option<String>,
}

/// Resolve `upsert_bound_key` declarations against the upsert conflict key.
///
/// Each bound member must be a non-nullable, repository-writable column with
/// no GraphQL surface. The per-column proof (aliases included) is the const
/// assertion over the entity's `SERVER_ONLY_COLUMNS`; the checks here give
/// the declaration its own diagnostics.
pub(super) fn resolve_upsert_bound_keys(
    input: &DeriveInput,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    entity_meta: &crate::entity::EntityMetadata,
    upsert_config: Option<&ResolvedUpsertConfig>,
    backend: BackendKind,
) -> syn::Result<Vec<ResolvedUpsertBoundKey>> {
    // A nested create writes a row from client input without the binding,
    // exactly as a generated create would (#893).
    if let (Some(declared), Some(span)) = (
        entity_meta.upsert_bound_keys.first(),
        nested_create_participation(input),
    ) {
        let mut error = syn::Error::new(
            declared.span,
            "upsert_bound_key cannot be combined with nested creates: a nested create has no principal binding and would store the key type's default value",
        );
        error.combine(syn::Error::new(span, "nested create declared here"));
        return Err(error);
    }
    let physical = |column: &str| crate::entity::relation_column_identity(backend, column, true);
    let same_column = |left: &str, right: &str| {
        if backend == BackendKind::Postgres {
            left == right
        } else {
            left.eq_ignore_ascii_case(right)
        }
    };
    let mut resolved: Vec<ResolvedUpsertBoundKey> = Vec::new();
    for declared in &entity_meta.upsert_bound_keys {
        let refuse = |reason: &str| {
            syn::Error::new(
                declared.span,
                format!("upsert_bound_key field `{}` {reason}", declared.field),
            )
        };
        let Some(config) = upsert_config else {
            return Err(syn::Error::new(
                declared.span,
                "upsert_bound_key requires graphql_entity upsert = \"...\" naming the bound field",
            ));
        };
        let field = config
            .fields
            .iter()
            .find(|field| field.rust_name == declared.field)
            .or_else(|| {
                config
                    .fields
                    .iter()
                    .find(|field| field.db_column == declared.field)
            })
            .ok_or_else(|| {
                refuse("must name a member of the upsert conflict key: only the key the conflict lookup uses can be bound")
            })?;
        if resolved
            .iter()
            .any(|key| key.field_name == field.field_name)
        {
            return Err(refuse("is bound more than once"));
        }
        if !field.meta.is_private || !field.meta.graphql_server_only() {
            return Err(refuse(
                "must be #[graphql_orm(private)] with no filter, order, subscribe, search, input or primary-key exposure: a principal-bound key has no GraphQL surface",
            ));
        }
        if is_option_type(&field.field_type) {
            return Err(refuse(
                "must not be nullable: a NULL key never conflicts, so every upsert would insert another row",
            ));
        }
        if !field.meta.write
            || field.meta.managed_version
            || field
                .meta
                .timestamp_behavior(&field.rust_name)
                .exclude_input
        {
            return Err(refuse(
                "must be a repository-writable column: the resolver stores the bound value through the create input",
            ));
        }
        if field.meta.transform_read.is_some()
            || field.meta.is_json_field
            || field.meta.spatial.is_some()
        {
            return Err(refuse(
                "must be stored and read as bound: no read transform, json or spatial mapping",
            ));
        }
        if field.meta.enum_text {
            return Err(refuse(
                "cannot be an enum_text field: a principal binds an identifier, not an enum value",
            ));
        }
        // No other generated writer may share the physical column: the
        // implicit timestamp writers, a version column, or a second field.
        let column = physical(&field.db_column);
        if ["created_at", "updated_at"]
            .iter()
            .any(|implicit| same_column(&column, implicit))
            || field.meta.is_version
            || field
                .meta
                .timestamp_behavior(&field.rust_name)
                .update_updated_at
        {
            return Err(refuse(
                "maps a column that generated writes maintain themselves (created_at, updated_at or a version column): the implicit writer would overwrite the bound key",
            ));
        }
        for other in fields {
            let Some(other_name) = other.ident.as_ref() else {
                continue;
            };
            let other_meta = parse_field_metadata(other)?;
            if *other_name == field.field_name || other_meta.is_relation || other_meta.skip_db {
                continue;
            }
            let other_rust = other_name.to_string();
            let other_column = physical(other_meta.db_column.as_deref().unwrap_or(&other_rust));
            if same_column(&column, &other_column) {
                return Err(refuse(&format!(
                    "shares its column with field `{other_rust}`: no second field may write a principal-bound column"
                )));
            }
        }
        resolved.push(ResolvedUpsertBoundKey {
            field_name: field.field_name.clone(),
            binding: declared.binding.clone(),
            db_column: field.db_column.clone(),
            mssql_type: field.meta.mssql_type.clone(),
        });
    }
    Ok(resolved)
}

pub(super) struct UpsertHelpersEmission {
    pub(super) upsert_result_definition: proc_macro2::TokenStream,
    pub(super) upsert_key_column_literals: Vec<syn::LitStr>,
    pub(super) upsert_helper_methods: proc_macro2::TokenStream,
    pub(super) principal_key_assertions: proc_macro2::TokenStream,
    pub(super) upsert_bound_key_pairs: Vec<(syn::Ident, syn::Type, Option<String>)>,
    pub(super) principal_key_update_reset: proc_macro2::TokenStream,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_upsert_helpers(
    backend: BackendKind,
    struct_name: &syn::Ident,
    create_input: &syn::Ident,
    upsert_result_type: &syn::Ident,
    upsert_result_type_str: &str,
    field_case_rule: &str,
    entity_result_field_name: &str,
    mutations_disabled: bool,
    upsert_config: Option<&ResolvedUpsertConfig>,
    upsert_bound_keys: &[ResolvedUpsertBoundKey],
) -> UpsertHelpersEmission {
    let upsert_result_definition = if !mutations_disabled && upsert_config.is_some() {
        let upsert_result_object = crate::wrapper_object::wrapper_object(quote! {
            #[derive(Debug, Clone)]
            #[graphql(name = #upsert_result_type_str, rename_fields = #field_case_rule)]
            pub struct #upsert_result_type {
                pub success: bool,
                pub error: ::std::option::Option<::std::string::String>,
                pub action: ::std::option::Option<::graphql_orm::graphql::orm::ChangeAction>,
                #[graphql(name = #entity_result_field_name)]
                pub entity: ::std::option::Option<#struct_name>,
            }
        });
        quote! {
            #upsert_result_object

            impl #upsert_result_type {
                pub fn ok(action: ::graphql_orm::graphql::orm::ChangeAction, entity: #struct_name) -> Self {
                    Self { success: true, error: ::std::option::Option::None, action: ::std::option::Option::Some(action), entity: ::std::option::Option::Some(entity) }
                }

                pub fn err(msg: impl ::std::convert::Into<::std::string::String>) -> Self {
                    Self { success: false, error: ::std::option::Option::Some(msg.into()), action: ::std::option::Option::None, entity: ::std::option::Option::None }
                }

                /// An acknowledged request that wrote nothing: the existing
                /// row, with no action.
                pub fn unchanged(entity: #struct_name) -> Self {
                    Self { success: true, error: ::std::option::Option::None, action: ::std::option::Option::None, entity: ::std::option::Option::Some(entity) }
                }
            }
        }
    } else {
        quote! {}
    };

    let upsert_key_columns: Vec<String> = upsert_config
        .as_ref()
        .map(|config| {
            config
                .fields
                .iter()
                .map(|field| field.db_column.to_string())
                .collect()
        })
        .unwrap_or_default();
    let upsert_key_column_literals: Vec<syn::LitStr> = upsert_key_columns
        .iter()
        .map(|column| syn::LitStr::new(column, struct_name.span()))
        .collect();
    let upsert_fetch_bind_tokens = upsert_config
        .as_ref()
        .map(|config| {
            config
                .fields
                .iter()
                .map(|field| {
                    let field_name = &field.field_name;
                    push_field_sql_value_tokens(
                        backend,
                        struct_name,
                        quote! { input.#field_name.clone() },
                        &field.field_type,
                        &field.meta,
                        quote! { ::graphql_orm::sqlx::Error },
                    )
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let upsert_helper_methods = if upsert_config.is_some() {
        quote! {
            #[doc(hidden)]
            fn __gom_upsert_key_values(
                input: &#create_input,
            ) -> ::graphql_orm::Result<::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>> {
                let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                #(#upsert_fetch_bind_tokens)*
                ::std::result::Result::Ok(bind_values)
            }
        }
    } else {
        quote! {}
    };
    let principal_key_assertions = upsert_bound_keys
        .iter()
        .map(|key| {
            let identity = crate::entity::relation_column_identity(backend, &key.db_column, true);
            let case_sensitive = backend == BackendKind::Postgres;
            let message = format!(
                "upsert_bound_key field `{}` of `{}` is not a server-only column; every field mapping its column must be #[graphql_orm(private)] with no filter, order, subscribe, search or input exposure, and #[graphql(skip)] when the entity derive does not generate its object; it cannot be a primary-key column; an entity certifies no column when its table or any column name is non-ASCII, longer than 63 bytes or starts with `__gom_`",
                key.field_name, struct_name
            );
            quote! {
                const _: () = assert!(
                    ::graphql_orm::graphql::orm::generated_relation_column_is_server_only(
                        <#struct_name as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::SERVER_ONLY_COLUMNS,
                        #identity,
                        #case_sensitive,
                    ),
                    concat!(#message),
                );
            }
        })
        .collect::<proc_macro2::TokenStream>();
    let upsert_bound_key_pairs: Vec<(syn::Ident, syn::Type, Option<String>)> = upsert_bound_keys
        .iter()
        .map(|key| {
            (
                key.field_name.clone(),
                key.binding.clone(),
                key.mssql_type.clone(),
            )
        })
        .collect();
    // Generated updates never assign a principal-bound column, whatever an
    // input transform put in the input.
    let principal_key_update_reset = upsert_bound_keys
        .iter()
        .map(|key| {
            let field_name = &key.field_name;
            quote! { input.#field_name = ::std::default::Default::default(); }
        })
        .collect::<proc_macro2::TokenStream>();
    UpsertHelpersEmission {
        upsert_result_definition,
        upsert_key_column_literals,
        upsert_helper_methods,
        principal_key_assertions,
        upsert_bound_key_pairs,
        principal_key_update_reset,
    }
}

pub(super) struct UpsertRepositoryInput<'a> {
    pub(super) backend: BackendKind,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) table_name: &'a str,
    pub(super) sql_table_name: &'a str,
    pub(super) select_columns_sql: &'a str,
    pub(super) create_input: &'a syn::Ident,
    pub(super) upsert_config: Option<&'a ResolvedUpsertConfig>,
    pub(super) composite_repository_mutations: bool,
    pub(super) upsert_key_column_literals: &'a [syn::LitStr],
    pub(super) upsert_insert_columns: &'a [String],
    pub(super) upsert_insert_values_numbered: &'a [String],
    pub(super) upsert_update_columns: &'a [String],
    pub(super) upsert_clock_expr: Option<&'static str>,
    pub(super) managed_version_column: Option<&'a str>,
    pub(super) upsert_insert_column_literals: &'a [syn::LitStr],
    pub(super) upsert_insert_value_literals: &'a [syn::LitStr],
    pub(super) upsert_conflict_column_literals: &'a [syn::LitStr],
    pub(super) upsert_update_column_literals: &'a [syn::LitStr],
    pub(super) managed_version_column_option: &'a proc_macro2::TokenStream,
    pub(super) create_mutation_field_literals: &'a [syn::LitStr],
    pub(super) upsert_change_field_literals: &'a [syn::LitStr],
    pub(super) upsert_unsigned_checks: &'a [proc_macro2::TokenStream],
    pub(super) repository_create_temporal_checks: &'a [proc_macro2::TokenStream],
    pub(super) upsert_clock: &'a proc_macro2::TokenStream,
    pub(super) created_pk_init: &'a proc_macro2::TokenStream,
    pub(super) created_pk_id_string: &'a proc_macro2::TokenStream,
    pub(super) prepend_pk_bind: &'a proc_macro2::TokenStream,
    pub(super) insert_binds_repo: &'a [proc_macro2::TokenStream],
    pub(super) upsert_change_binds_repo: &'a [proc_macro2::TokenStream],
    pub(super) repository_upsert_entity_id: &'a proc_macro2::TokenStream,
    pub(super) queue_changed_event_is_async: bool,
    pub(super) has_propagation: bool,
    pub(super) has_companions: bool,
}

pub(super) fn emit_upsert_repository_and_trait(
    input: UpsertRepositoryInput<'_>,
) -> (proc_macro2::TokenStream, proc_macro2::TokenStream) {
    let UpsertRepositoryInput {
        backend,
        struct_name,
        backend_marker,
        table_name,
        sql_table_name,
        select_columns_sql,
        create_input,
        upsert_config,
        composite_repository_mutations,
        upsert_key_column_literals,
        upsert_insert_columns,
        upsert_insert_values_numbered,
        upsert_update_columns,
        upsert_clock_expr,
        managed_version_column,
        upsert_insert_column_literals,
        upsert_insert_value_literals,
        upsert_conflict_column_literals,
        upsert_update_column_literals,
        managed_version_column_option,
        create_mutation_field_literals,
        upsert_change_field_literals,
        upsert_unsigned_checks,
        repository_create_temporal_checks,
        upsert_clock,
        created_pk_init,
        created_pk_id_string,
        prepend_pk_bind,
        insert_binds_repo,
        upsert_change_binds_repo,
        repository_upsert_entity_id,
        queue_changed_event_is_async,
        has_propagation,
        has_companions,
    } = input;
    let queue_change_with_before = super::repository_extensions::queue_change_with_before_override(
        has_propagation,
        has_companions,
        backend_marker,
        quote! { __gom_upsert_queue_change_with_before },
        Some(quote! { __gom_upsert_note_relation_write }),
    );
    let queue_change_future = super::repository_extensions::queue_changed_event_future_expr(
        queue_changed_event_is_async,
        quote! { hook_ctx },
        quote! { action },
        quote! { entity },
    );
    let upsert_repository_method = if upsert_config.is_some() {
        quote! {
            pub async fn upsert(
                db: &::graphql_orm::db::Database<#backend_marker>,
                input: #create_input,
            ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::UpsertOutcome<Self>> {
                ::graphql_orm::__private::repository_write::__upsert::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    input,
                )
                .await
            }

            /// Upsert multiple entity records transactionally using the configured upsert key.
            pub async fn upsert_many<I>(
                db: &::graphql_orm::db::Database<#backend_marker>,
                inputs: I,
            ) -> ::graphql_orm::Result<::std::vec::Vec<::graphql_orm::graphql::orm::UpsertOutcome<Self>>>
            where
                I: ::std::iter::IntoIterator<Item = #create_input>,
            {
                ::graphql_orm::__private::repository_write::__upsert_many::<Self, #backend_marker, I>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    inputs,
                )
                .await
            }
        }
    } else {
        quote! {}
    };
    let upsert_trait_impl = if let Some(config) = upsert_config {
        let upsert_conflict_columns: Vec<String> = config
            .fields
            .iter()
            .map(|field| field.db_column.clone())
            .collect();
        let upsert_bound_columns: Vec<String> = config
            .fields
            .iter()
            .filter(|field| field.compares_bind)
            .map(|field| field.db_column.clone())
            .collect();
        let upsert_bound_columns_const = if upsert_bound_columns.is_empty() {
            quote! {}
        } else {
            quote! {
                const __GOM_UPSERT_BOUND_COLUMNS: &'static [&'static str] = &[#(#upsert_bound_columns),*];
            }
        };
        let upsert_key_col_refs: Vec<&str> =
            upsert_conflict_columns.iter().map(String::as_str).collect();
        let upsert_where_clause = backend_render_key_where_clause(backend, &upsert_key_col_refs);
        let (lock_hint, lock_suffix) =
            backend_row_lock_clauses(backend, StaticRowLockMode::ForUpdate);
        let upsert_select_sql = format!(
            "SELECT {select_columns_sql} FROM {sql_table_name}{lock_hint} WHERE {upsert_where_clause}{lock_suffix}"
        );
        let upsert_sql = backend_render_upsert_sql(
            backend,
            table_name,
            upsert_insert_columns,
            upsert_insert_values_numbered,
            &upsert_conflict_columns,
            &upsert_bound_columns,
            upsert_update_columns,
            upsert_clock_expr,
            managed_version_column,
        );
        quote! {
            impl ::graphql_orm::__private::repository_write::GeneratedUpsertRepository for #struct_name {
                type RepoBackend = #backend_marker;
                type CreateInput = #create_input;

                const __GOM_UPSERT_REQUIRE_COMPOSITE_POLICY: bool = #composite_repository_mutations;
                const __GOM_UPSERT_SELECT_SQL: &'static str = #upsert_select_sql;
                const __GOM_UPSERT_SQL: &'static str = #upsert_sql;
                const __GOM_UPSERT_KEY_COLUMNS: &'static [&'static str] = &[#(#upsert_key_column_literals),*];
                const __GOM_UPSERT_INSERT_COLUMNS: &'static [&'static str] = &[#(#upsert_insert_column_literals),*];
                const __GOM_UPSERT_INSERT_VALUES: &'static [&'static str] = &[#(#upsert_insert_value_literals),*];
                const __GOM_UPSERT_CONFLICT_COLUMNS: &'static [&'static str] = &[#(#upsert_conflict_column_literals),*];
                #upsert_bound_columns_const
                const __GOM_UPSERT_EXPLICIT_COLUMNS: &'static [&'static str] = &[#(#upsert_update_columns),*];
                const __GOM_UPSERT_UPDATE_COLUMNS: &'static [&'static str] = &[#(#upsert_update_column_literals),*];
                const __GOM_UPSERT_MANAGED_VERSION_COLUMN: ::std::option::Option<&'static str> = #managed_version_column_option;
                const __GOM_CREATE_FIELDS: &'static [::graphql_orm::graphql::orm::GeneratedCreateField<#create_input>] = Self::__GOM_CREATE_FIELDS;
                const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str] = &[#(#create_mutation_field_literals),*];
                const __GOM_UPSERT_CHANGE_FIELDS: &'static [&'static str] = &[#(#upsert_change_field_literals),*];

                #[allow(unused_variables)]
                fn __gom_upsert_validate_input(input: &Self::CreateInput) -> ::graphql_orm::Result<()> {
                    #(#repository_create_temporal_checks)*
                    #(#upsert_unsigned_checks)*
                    ::std::result::Result::Ok(())
                }

                #[allow(unused_variables)]
                fn __gom_upsert_validate_temporal_input(input: &Self::CreateInput) -> ::graphql_orm::Result<()> {
                    #(#repository_create_temporal_checks)*
                    ::std::result::Result::Ok(())
                }

                fn __gom_upsert_key_values(
                    input: &Self::CreateInput,
                ) -> ::graphql_orm::Result<::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>> {
                    Self::__gom_upsert_key_values(input)
                }

                fn __gom_upsert_clock() -> ::std::option::Option<&'static str> {
                    #upsert_clock
                }

                #[allow(unused_imports, unused_variables)]
                fn __gom_prepare_upsert(
                    input: &Self::CreateInput,
                ) -> ::graphql_orm::Result<(::std::string::String, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>)> {
                    use ::graphql_orm::graphql::orm::{DatabaseEntity, SqlValue};
                    #created_pk_init
                    let created_pk_id = #created_pk_id_string;
                    let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                    #prepend_pk_bind
                    #(#insert_binds_repo)*
                    ::std::result::Result::Ok((created_pk_id, bind_values))
                }

                #[allow(unused_imports, unused_variables)]
                fn __gom_upsert_update_change_binds(
                    input: &Self::CreateInput,
                ) -> ::graphql_orm::Result<::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>> {
                    use ::graphql_orm::graphql::orm::SqlValue;
                    let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                    #(#upsert_change_binds_repo)*
                    ::std::result::Result::Ok(bind_values)
                }

                fn __gom_upsert_entity_id(&self) -> ::std::string::String {
                    let entity = self;
                    #repository_upsert_entity_id
                }

                fn __gom_upsert_capture_state(&self) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::EntityState> {
                    Self::__gom_capture_entity_state(self)
                }

                fn __gom_upsert_require_version_headroom(&self) -> ::graphql_orm::Result<()> {
                    Self::__gom_require_managed_version_headroom(self)
                }

                fn __gom_upsert_require_version_advanced(
                    previous: ::std::option::Option<&Self>,
                    current: &Self,
                ) -> ::graphql_orm::Result<()> {
                    Self::__gom_require_managed_version_advanced(previous, current)
                }

                fn __gom_upsert_queue_change<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    action: ::graphql_orm::graphql::orm::ChangeAction,
                    entity: &'a Self,
                ) -> impl ::std::future::Future<Output = ::graphql_orm::Result<()>> + ::std::marker::Send + 'a {
                    #queue_change_future
                }

                #queue_change_with_before
            }

            impl ::graphql_orm::graphql::orm::MutationContextUpsert<#backend_marker> for #struct_name {
                type UpsertInput = #create_input;

                fn upsert_in_mutation_context<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    input: Self::UpsertInput,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::UpsertOutcome<Self>>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__upsert_in_mutation_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            hook_ctx,
                            input,
                        ),
                    )
                }
            }
        }
    } else {
        quote! {}
    };
    (upsert_repository_method, upsert_trait_impl)
}
