use super::primary_key::PrimaryKeyField;
use super::upsert::ResolvedUpsertConfig;
use crate::backend::{
    BackendKind, StaticRowLockMode, backend_delimit_identifier_path,
    backend_render_insert_if_absent_sql, backend_render_key_where_clause,
    backend_render_key_where_qmarks, backend_render_table_identifier_path,
    backend_row_lock_clauses,
};
use crate::entity::EntityMetadata;
use quote::quote;

pub(super) struct AppendOnlySurfaceInput<'a> {
    pub(super) backend: BackendKind,
    pub(super) entity_meta: &'a EntityMetadata,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) entity_name_lit: &'a str,
    pub(super) sql_table_name: &'a str,
    pub(super) select_columns_sql: &'a str,
    pub(super) primary_key_fields: &'a [PrimaryKeyField],
    pub(super) pk_type_ty: &'a syn::Type,
    pub(super) mssql_identity_pk: bool,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) has_composite_primary_key: bool,
    pub(super) mutations_disabled: bool,
    pub(super) emits_append_only_write_placeholder: bool,
    pub(super) write_placeholder_description: &'a str,
    pub(super) write_placeholder_field: &'a str,
    pub(super) pk_id_for_entity: &'a proc_macro2::TokenStream,
    pub(super) result_type_str: &'a str,
    pub(super) field_case_rule: &'a str,
    pub(super) result_type: &'a syn::Ident,
    pub(super) result_error_code_field: &'a proc_macro2::TokenStream,
    pub(super) entity_result_field_name: &'a str,
    pub(super) omitted_mutation_root: &'a proc_macro2::TokenStream,
    pub(super) mutations_struct: &'a syn::Ident,
    pub(super) create_method: &'a proc_macro2::TokenStream,
    pub(super) changed_event_str: &'a str,
    pub(super) changed_event: &'a syn::Ident,
    pub(super) change_kind_field_name: &'a str,
    pub(super) subscription_identity_type: &'a proc_macro2::TokenStream,
    pub(super) subscription_extra_key_field: &'a proc_macro2::TokenStream,
    pub(super) source_entity_field_name: &'a str,
    pub(super) source_id_field_name: &'a str,
    pub(super) create_input: &'a syn::Ident,
    pub(super) create_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) shared_create_field_descriptor: &'a proc_macro2::TokenStream,
    pub(super) create_input_definition: &'a proc_macro2::TokenStream,
    pub(super) changed_frame_object: &'a proc_macro2::TokenStream,
    pub(super) generated_subscription_surface: &'a proc_macro2::TokenStream,
    pub(super) subscription_key_method: &'a proc_macro2::TokenStream,
    pub(super) propagated_subscription_emitter: &'a proc_macro2::TokenStream,
    pub(super) subscription_key_visibility: &'a proc_macro2::TokenStream,
    pub(super) propagation_blocks: &'a [proc_macro2::TokenStream],
    pub(super) has_search_write_maintenance: bool,
    pub(super) is_repository_entity: bool,
    pub(super) changed_replay: bool,
    pub(super) propagation_entity_key: &'a proc_macro2::TokenStream,
    pub(super) propagated_event_id: &'a proc_macro2::TokenStream,
    pub(super) subscription_key_initializer: &'a proc_macro2::TokenStream,
    pub(super) insert_sql: &'a str,
    pub(super) create_mutation_field_literals: &'a [syn::LitStr],
    pub(super) created_key_init: &'a proc_macro2::TokenStream,
    pub(super) created_key_id: &'a proc_macro2::TokenStream,
    pub(super) prepend_pk_bind: &'a proc_macro2::TokenStream,
    pub(super) insert_binds_repo: &'a [proc_macro2::TokenStream],
    pub(super) repository_create_temporal_checks: &'a [proc_macro2::TokenStream],
    pub(super) keyset_trait_impl: &'a proc_macro2::TokenStream,
}

pub(super) fn emit_append_only_surface(
    args: AppendOnlySurfaceInput<'_>,
) -> proc_macro2::TokenStream {
    let AppendOnlySurfaceInput {
        backend,
        entity_meta,
        struct_name,
        entity_name_lit,
        sql_table_name,
        select_columns_sql,
        primary_key_fields,
        pk_type_ty,
        mssql_identity_pk,
        backend_marker,
        has_composite_primary_key,
        mutations_disabled,
        emits_append_only_write_placeholder,
        write_placeholder_description,
        write_placeholder_field,
        pk_id_for_entity,
        result_type_str,
        field_case_rule,
        result_type,
        result_error_code_field,
        entity_result_field_name,
        omitted_mutation_root,
        mutations_struct,
        create_method,
        changed_event_str,
        changed_event,
        change_kind_field_name,
        subscription_identity_type,
        subscription_extra_key_field,
        source_entity_field_name,
        source_id_field_name,
        create_input,
        create_input_fields,
        shared_create_field_descriptor,
        create_input_definition,
        changed_frame_object,
        generated_subscription_surface,
        subscription_key_method,
        propagated_subscription_emitter,
        subscription_key_visibility,
        propagation_blocks,
        has_search_write_maintenance,
        is_repository_entity,
        changed_replay,
        propagation_entity_key,
        propagated_event_id,
        subscription_key_initializer,
        insert_sql,
        create_mutation_field_literals,
        created_key_init,
        created_key_id,
        prepend_pk_bind,
        insert_binds_repo,
        repository_create_temporal_checks,
        keyset_trait_impl,
    } = args;
    if entity_meta.append_only {
        // An object type needs one field. Without a public create field the
        // root keeps an introspection-hidden placeholder, like the composite
        // and read-only stubs, so schema_roots! can still merge it.
        // It is the same described, unsatisfiable placeholder as the
        // write-less roots above, so routers and the catalogue see it.
        let append_only_mutation_placeholder = if emits_append_only_write_placeholder {
            quote! {
                #[doc = #write_placeholder_description]
                #[graphql(name = #write_placeholder_field, visible = false)]
                async fn __gom_public_create_unavailable(
                    &self,
                ) -> ::graphql_orm::async_graphql::Result<bool> {
                    ::std::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::forbidden().into_graphql_error())
                }
            }
        } else {
            quote! {}
        };
        let append_event_source_id = if has_composite_primary_key {
            quote! { ::graphql_orm::graphql::orm::composite_key_id(&Self::__gom_key_values(&id)) }
        } else {
            pk_id_for_entity.clone()
        };
        let result_object = if mutations_disabled {
            quote! {}
        } else {
            crate::wrapper_object::wrapper_object(quote! {
            #[derive(Debug, Clone)]
            #[graphql(name = #result_type_str, rename_fields = #field_case_rule)]
            pub struct #result_type {
                pub success: bool,
                pub error: ::std::option::Option<::std::string::String>,
                #result_error_code_field
                #[graphql(name = #entity_result_field_name)]
                pub entity: ::std::option::Option<#struct_name>,
            }
            })
        };
        let append_propagation_body = if propagation_blocks.is_empty() {
            quote! {
                let _ = (hook_ctx, action, entity, source_entity, source_id, path, visited, provenance);
                ::std::boxed::Box::pin(::std::future::ready(::std::result::Result::Ok(())))
            }
        } else {
            quote! {
                ::std::boxed::Box::pin(async move {
                    if provenance.len() >= ::graphql_orm::graphql::subscriptions::MAX_SUBSCRIPTION_PROVENANCE_HOPS
                        || visited.len() >= ::graphql_orm::graphql::subscriptions::MAX_SUBSCRIPTION_PROPAGATION_EVENTS { return ::std::result::Result::Ok(()); }
                    #(#propagation_blocks)* ::std::result::Result::Ok(())
                })
            }
        };
        let has_propagation = !propagation_blocks.is_empty();
        let has_companions = !entity_meta.changed_companions.is_empty();
        let queue_changed_event_is_async =
            has_search_write_maintenance || has_propagation || has_companions;
        let append_queue_changed_event_method =
            super::repository_extensions::emit_queue_changed_event_method(
                backend_marker,
                changed_event,
                entity_name_lit,
                quote! {{
                    let id = #propagation_entity_key;
                    #changed_event {
                        action,
                        change_kind: ::graphql_orm::graphql::orm::ChangeKind::Direct,
                        id: #propagated_event_id,
                        #subscription_key_initializer
                        source_entity: ::std::option::Option::None,
                        source_id: ::std::option::Option::None,
                        path: ::std::vec::Vec::new(),
                        entity: ::std::option::Option::Some(entity.clone()),
                    }
                }},
                quote! {{
                    let id = #propagation_entity_key;
                    #append_event_source_id
                }},
                has_search_write_maintenance,
                has_propagation,
                is_repository_entity,
                changed_replay,
                &entity_meta.changed_companions,
            );
        let append_companion_source_impls =
            super::repository_extensions::emit_changed_companion_source_impls(
                struct_name,
                &entity_meta.changed_companions,
            );
        let append_queue_change_future =
            super::repository_extensions::queue_changed_event_future_expr(
                queue_changed_event_is_async,
                quote! { hook_ctx },
                quote! { action },
                quote! { entity },
            );
        let append_mutation_root = if mutations_disabled {
            omitted_mutation_root.clone()
        } else {
            quote! {
            #[derive(Default)]
            pub struct #mutations_struct;

            #[::graphql_orm::async_graphql::Object]
            impl #mutations_struct {
                    #create_method
                    #append_only_mutation_placeholder
            }
            }
        };
        let changed_event_object = crate::wrapper_object::wrapper_object(quote! {
            #[derive(Debug, Clone, ::graphql_orm::serde::Serialize, ::graphql_orm::serde::Deserialize)]
            #[serde(crate = "::graphql_orm::serde")]
            #[graphql(name = #changed_event_str, rename_fields = #field_case_rule)]
            pub struct #changed_event {
                pub action: ::graphql_orm::graphql::orm::ChangeAction,
                #[graphql(name = #change_kind_field_name)]
                pub change_kind: ::graphql_orm::graphql::orm::ChangeKind,
                pub id: #subscription_identity_type,
                #subscription_extra_key_field
                #[graphql(name = #source_entity_field_name)]
                pub source_entity: ::std::option::Option<::std::string::String>,
                #[graphql(name = #source_id_field_name)]
                pub source_id: ::std::option::Option<::std::string::String>,
                pub path: ::std::vec::Vec<::std::string::String>,
                #[graphql(name = #entity_result_field_name)]
                pub entity: ::std::option::Option<#struct_name>,
            }
        });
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
        let select_for_mode = |mode| {
            let (hint, suffix) = backend_row_lock_clauses(backend, mode);
            format!(
                "SELECT {select_columns_sql} FROM {sql_table_name}{hint} WHERE {key_where_clause}{suffix}"
            )
        };
        let append_select_sql = select_for_mode(StaticRowLockMode::None);
        let append_select_created_sql = select_for_mode(StaticRowLockMode::CreatedRowReadback);
        let append_select_for_update_sql = select_for_mode(StaticRowLockMode::ForUpdate);
        let mssql_identity_append_impl = if mssql_identity_pk {
            quote! {
                const __GOM_MSSQL_IDENTITY: bool = true;

                fn __gom_identity_key_from_i64(
                    value: i64,
                ) -> ::graphql_orm::Result<(::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>, ::std::string::String)> {
                    let key = ::graphql_orm::__private::repository_write::__convert_mssql_identity::<#pk_type_ty>(value)?;
                    ::std::result::Result::Ok((Self::__gom_key_values(&key), key.to_string()))
                }
            }
        } else {
            quote! {}
        };
        quote! {
            #[derive(Clone, Debug)]
            pub struct #create_input { #(#create_input_fields)* }

            #shared_create_field_descriptor

            #create_input_definition

            #result_object

            #changed_event_object

            #changed_frame_object

            #append_mutation_root

            #generated_subscription_surface

            impl #struct_name {
                #[doc(hidden)]
                fn __gom_runtime_error(message: impl ::std::convert::Into<::std::string::String>) -> ::graphql_orm::sqlx::Error {
                    ::graphql_orm::sqlx::Error::Protocol(message.into())
                }

                #subscription_key_method
                #propagated_subscription_emitter

                #[doc(hidden)]
                #[allow(clippy::too_many_arguments)]
                #subscription_key_visibility fn __gom_propagate_changed_event<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    action: ::graphql_orm::graphql::orm::ChangeAction,
                    entity: &'a Self,
                    source_entity: &'a str,
                    source_id: &'a str,
                    path: ::std::vec::Vec<::std::string::String>,
                    visited: &'a mut ::std::collections::HashSet<::std::string::String>,
                    provenance: &'a [::graphql_orm::graphql::subscriptions::SubscriptionEventSource<#backend_marker>],
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                    #append_propagation_body
                }

                #append_queue_changed_event_method

                #[doc(hidden)]
                fn __gom_capture_entity_state(
                    entity: &Self,
                ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::EntityState> {
                    ::graphql_orm::graphql::orm::entity_state_for_entity(entity)
                }

                pub async fn insert(db: &::graphql_orm::db::Database<#backend_marker>, input: #create_input) -> ::graphql_orm::Result<Self> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_insert::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        input,
                    )
                    .await
                }

            }

            impl ::graphql_orm::__private::repository_write::GeneratedAppendOnlyRepository for #struct_name {
                type RepoBackend = #backend_marker;
                type CreateInput = #create_input;

                const __GOM_INSERT_SQL: &'static str = #insert_sql;
                const __GOM_SELECT_BY_KEY_SQL: &'static str = #append_select_sql;
                const __GOM_SELECT_BY_KEY_CREATED_SQL: &'static str = #append_select_created_sql;
                const __GOM_SELECT_BY_KEY_FOR_UPDATE_SQL: &'static str = #append_select_for_update_sql;
                #mssql_identity_append_impl
                const __GOM_CREATE_FIELDS: &'static [::graphql_orm::graphql::orm::GeneratedCreateField<#create_input>] = Self::__GOM_CREATE_FIELDS;
                const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str] = &[#(#create_mutation_field_literals),*];

                #[allow(unused_imports, unused_variables)]
                fn __gom_prepare_insert(
                    input: &Self::CreateInput,
                ) -> ::graphql_orm::Result<(::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>, ::std::string::String, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>)> {
                    use ::graphql_orm::graphql::orm::{DatabaseEntity, SqlValue};
                    #created_key_init
                    let created_key_id = #created_key_id;
                    let mut bind_values: ::std::vec::Vec<SqlValue> = ::std::vec::Vec::new();
                    #prepend_pk_bind
                    #(#insert_binds_repo)*
                    ::std::result::Result::Ok((Self::__gom_key_values(&created_pk), created_key_id, bind_values))
                }

                #[allow(unused_variables)]
                fn __gom_validate_create_input(input: &Self::CreateInput) -> ::graphql_orm::Result<()> {
                    #(#repository_create_temporal_checks)*
                    ::std::result::Result::Ok(())
                }

                fn __gom_capture_state(&self) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::EntityState> {
                    Self::__gom_capture_entity_state(self)
                }

                fn __gom_queue_change<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    action: ::graphql_orm::graphql::orm::ChangeAction,
                    entity: &'a Self,
                ) -> impl ::std::future::Future<Output = ::graphql_orm::Result<()>> + ::std::marker::Send + 'a {
                    #append_queue_change_future
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextInsert<#backend_marker> for #struct_name {
                type CreateInput = #create_input;
                fn insert_in_mutation_context<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    input: Self::CreateInput,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<Self>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__append_only_insert_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            hook_ctx,
                            input,
                        ),
                    )
                }
            }

            #append_companion_source_impls
            #keyset_trait_impl
        }
    } else {
        quote! {}
    }
}

/// Requote the pushed `SET` clauses of a composite-key update by column, as
/// every composite-key `UPDATE` (repository or GraphQL) does.
pub(super) fn composite_requote_set_clauses(
    backend: BackendKind,
    backend_marker: &proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    if backend == BackendKind::Mssql {
        quote! {}
    } else {
        quote! {
            let dialect = <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT;
            for (clause, column) in set_clauses.iter_mut().zip(changed_fields.iter()) {
                let rhs = clause.split_once('=').map(|(_, rhs)| rhs.trim()).unwrap_or("?");
                *clause = ::std::format!(
                    "{} = {rhs}",
                    ::graphql_orm::graphql::orm::SqlDialect::quote_identifier_path(&dialect, column)
                );
            }
        }
    }
}

pub(super) struct CompositeMutationSurfaceInput<'a> {
    pub(super) backend: BackendKind,
    pub(super) composite_repository_mutations: bool,
    pub(super) mssql_composite_writes: bool,
    pub(super) table_name: &'a str,
    pub(super) composite_select_columns_sql: &'a str,
    pub(super) primary_key_fields: &'a [PrimaryKeyField],
    pub(super) upsert_config: Option<&'a ResolvedUpsertConfig>,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) entity_name_lit: &'a str,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) create_input: &'a syn::Ident,
    pub(super) create_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) shared_create_field_descriptor: &'a proc_macro2::TokenStream,
    pub(super) update_input: &'a syn::Ident,
    pub(super) update_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) update_assignment_helpers: &'a proc_macro2::TokenStream,
    pub(super) key_type: &'a syn::Ident,
    pub(super) where_input: &'a syn::Ident,
    pub(super) changed_event: &'a syn::Ident,
    pub(super) has_search_write_maintenance: bool,
    pub(super) has_propagation: bool,
    pub(super) is_repository_entity: bool,
    pub(super) changed_replay: bool,
    pub(super) changed_companions: &'a [(syn::Path, proc_macro2::Span)],
    pub(super) upsert_helper_methods: &'a proc_macro2::TokenStream,
    pub(super) upsert_repository_method: &'a proc_macro2::TokenStream,
    pub(super) upsert_insert_columns: &'a [String],
    pub(super) upsert_insert_values_numbered: &'a [String],
    pub(super) upsert_insert_column_literals: &'a [syn::LitStr],
    pub(super) upsert_insert_value_literals: &'a [syn::LitStr],
    pub(super) create_mutation_field_literals: &'a [syn::LitStr],
    pub(super) managed_version_column: Option<&'a str>,
    pub(super) managed_version_column_option: &'a proc_macro2::TokenStream,
    pub(super) insert_binds_repo: &'a [proc_macro2::TokenStream],
    pub(super) repository_create_temporal_checks: &'a [proc_macro2::TokenStream],
    pub(super) update_input_checks: &'a [proc_macro2::TokenStream],
    pub(super) update_assignments_repo_call: &'a proc_macro2::TokenStream,
    pub(super) repository_updated_at: &'a proc_macro2::TokenStream,
    pub(super) repository_version_assignment: &'a proc_macro2::TokenStream,
    pub(super) upsert_trait_impl: &'a proc_macro2::TokenStream,
}

pub(super) fn emit_composite_mutation_surface(
    args: CompositeMutationSurfaceInput<'_>,
) -> proc_macro2::TokenStream {
    let CompositeMutationSurfaceInput {
        backend,
        composite_repository_mutations,
        mssql_composite_writes,
        table_name,
        composite_select_columns_sql,
        primary_key_fields,
        upsert_config,
        struct_name,
        entity_name_lit,
        backend_marker,
        create_input,
        create_input_fields,
        shared_create_field_descriptor,
        update_input,
        update_input_fields,
        update_assignment_helpers,
        key_type,
        where_input,
        changed_event,
        has_search_write_maintenance,
        has_propagation,
        is_repository_entity,
        changed_replay,
        changed_companions,
        upsert_helper_methods,
        upsert_repository_method,
        upsert_insert_columns,
        upsert_insert_values_numbered,
        upsert_insert_column_literals,
        upsert_insert_value_literals,
        create_mutation_field_literals,
        managed_version_column,
        managed_version_column_option,
        insert_binds_repo,
        repository_create_temporal_checks,
        update_input_checks,
        update_assignments_repo_call,
        repository_updated_at,
        repository_version_assignment,
        upsert_trait_impl,
    } = args;
    if composite_repository_mutations {
        let key_from_entity = primary_key_fields
            .iter()
            .map(|key| {
                let field = &key.field_name;
                quote! { #field: entity.#field.clone(), }
            })
            .collect::<Vec<_>>();
        let key_from_input = primary_key_fields
            .iter()
            .map(|key| {
                let field = &key.field_name;
                quote! { #field: input.#field.clone(), }
            })
            .collect::<Vec<_>>();
        let insert_if_absent_conflicts = if let Some(config) = upsert_config {
            config
                .fields
                .iter()
                .map(|field| field.db_column.clone())
                .collect::<Vec<_>>()
        } else {
            primary_key_fields
                .iter()
                .map(|key| {
                    key.meta
                        .db_column
                        .clone()
                        .unwrap_or_else(|| key.rust_name.clone())
                })
                .collect::<Vec<_>>()
        };
        let insert_if_absent_conflict_literals = insert_if_absent_conflicts
            .iter()
            .map(|column| syn::LitStr::new(column, struct_name.span()))
            .collect::<Vec<_>>();
        let fetch_existing_after_conflict = if upsert_config.is_some() {
            quote! {
                ::graphql_orm::__private::repository_write::__fetch_by_upsert::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    lookup_input,
                )
            }
        } else {
            quote! {
                ::graphql_orm::__private::repository_write::__composite_fetch_by_key_locking::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    key,
                    ::graphql_orm::__private::repository_write::RowLockMode::ForUpdate,
                )
            }
        };
        let has_companions = !changed_companions.is_empty();
        let queue_changed_event_is_async =
            has_search_write_maintenance || has_propagation || has_companions;
        let composite_queue_changed_event_method =
            super::repository_extensions::emit_queue_changed_event_method(
                backend_marker,
                changed_event,
                entity_name_lit,
                quote! {{
                    let id = Self::__gom_entity_key(entity);
                    let source_id = ::graphql_orm::graphql::orm::composite_key_id(&Self::__gom_key_values(&id));
                    #changed_event {
                        action,
                        change_kind: ::graphql_orm::graphql::orm::ChangeKind::Direct,
                        id: source_id,
                        key: id,
                        source_entity: ::std::option::Option::None,
                        source_id: ::std::option::Option::None,
                        path: ::std::vec::Vec::new(),
                        entity: ::std::option::Option::Some(entity.clone()),
                    }
                }},
                quote! {
                    ::graphql_orm::graphql::orm::composite_key_id(&Self::__gom_key_values(&Self::__gom_entity_key(entity)))
                },
                has_search_write_maintenance,
                has_propagation,
                is_repository_entity,
                changed_replay,
                changed_companions,
            );
        let composite_companion_source_impls =
            super::repository_extensions::emit_changed_companion_source_impls(
                struct_name,
                changed_companions,
            );
        let composite_queue_change_with_before =
            super::repository_extensions::queue_change_with_before_override(
                has_propagation,
                has_companions,
                backend_marker,
                quote! { __gom_queue_change_with_before },
                Some(quote! { __gom_composite_note_relation_write }),
            );
        let composite_queue_change_future =
            super::repository_extensions::queue_changed_event_future_expr(
                queue_changed_event_is_async,
                quote! { hook_ctx },
                quote! { action },
                quote! { entity },
            );
        let rendered_table = backend_render_table_identifier_path(backend, table_name);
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
        let key_where_qmarks = backend_render_key_where_qmarks(backend, &key_columns);
        let managed_version_guard = match managed_version_column {
            Some(column) => format!(
                " AND {} < {}",
                backend_delimit_identifier_path(backend, column),
                i64::MAX
            ),
            None => String::new(),
        };
        let composite_select_for_mode = |mode| {
            let (hint, suffix) = backend_row_lock_clauses(backend, mode);
            format!(
                "SELECT {composite_select_columns_sql} FROM {rendered_table}{hint} WHERE {key_where_clause}{suffix}"
            )
        };
        let composite_select_sql = composite_select_for_mode(StaticRowLockMode::None);
        let composite_select_created_sql =
            composite_select_for_mode(StaticRowLockMode::CreatedRowReadback);
        let composite_select_for_update_sql =
            composite_select_for_mode(StaticRowLockMode::ForUpdate);
        let composite_insert_cols = upsert_insert_columns
            .iter()
            .map(|column| backend_delimit_identifier_path(backend, column))
            .collect::<Vec<_>>()
            .join(", ");
        let composite_insert_sql = format!(
            "INSERT INTO {rendered_table} ({composite_insert_cols}) VALUES ({})",
            upsert_insert_values_numbered.join(", ")
        );
        let composite_insert_if_absent_sql = backend_render_insert_if_absent_sql(
            backend,
            table_name,
            upsert_insert_columns,
            upsert_insert_values_numbered,
            &insert_if_absent_conflicts,
        );
        let composite_delete_sql = format!("DELETE FROM {rendered_table} WHERE {key_where_clause}");
        let composite_update_prefix_sql = format!("UPDATE {rendered_table} SET ");
        let composite_update_where_sql =
            format!(" WHERE {key_where_qmarks}{managed_version_guard}");
        let requote_set_clauses = composite_requote_set_clauses(backend, backend_marker);

        quote! {
            #[derive(Clone, Debug)]
            pub struct #create_input { #(#create_input_fields)* }

            #shared_create_field_descriptor

            #[derive(Clone, Debug, Default)]
            pub struct #update_input { #(#update_input_fields)* }

            #update_assignment_helpers

            impl #struct_name {
                #[doc(hidden)]
                fn __gom_entity_key(entity: &Self) -> #key_type {
                    #key_type { #(#key_from_entity)* }
                }

                #[doc(hidden)]
                fn __gom_event_id(key: &#key_type) -> ::std::string::String {
                    ::graphql_orm::graphql::orm::composite_key_id(&Self::__gom_key_values(key))
                }

                #composite_queue_changed_event_method

                #[doc(hidden)]
                fn __gom_capture_entity_state(entity: &Self) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::EntityState> {
                    ::graphql_orm::graphql::orm::entity_state_for_entity(entity)
                }

                #upsert_helper_methods

                pub async fn insert(db: &::graphql_orm::db::Database<#backend_marker>, input: #create_input) -> ::graphql_orm::Result<Self> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_insert::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        input,
                    )
                    .await
                }

                pub async fn insert_if_absent(
                    db: &::graphql_orm::db::Database<#backend_marker>, input: #create_input,
                ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::InsertIfAbsentOutcome<Self>> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_insert_if_absent::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        input,
                    )
                    .await
                }

                pub async fn update_by_key(
                    db: &::graphql_orm::db::Database<#backend_marker>, key: &#key_type, input: #update_input,
                ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_update_by_key::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        key,
                        input,
                    )
                    .await
                }

                pub async fn delete_by_key(
                    db: &::graphql_orm::db::Database<#backend_marker>, key: &#key_type,
                ) -> ::graphql_orm::Result<bool> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_delete_by_key::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        key,
                    )
                    .await
                }

                pub async fn update_where_bounded(
                    db: &::graphql_orm::db::Database<#backend_marker>,
                    where_input: #where_input,
                    input: #update_input,
                    limit: ::graphql_orm::graphql::orm::MutationLimit,
                ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_update_where_bounded::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        where_input,
                        input,
                        limit,
                    )
                    .await
                }

                pub async fn delete_where_bounded(
                    db: &::graphql_orm::db::Database<#backend_marker>,
                    where_input: #where_input,
                    limit: ::graphql_orm::graphql::orm::MutationLimit,
                ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_delete_where_bounded::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        where_input,
                        limit,
                    )
                    .await
                }

                pub async fn update_if(
                    db: &::graphql_orm::db::Database<#backend_marker>,
                    key: &#key_type,
                    expected: #where_input,
                    input: #update_input,
                ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::PredicateUpdateOutcome<Self>> {
                    ::graphql_orm::__private::repository_write::__run_mutation_context_update_if::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        key,
                        expected,
                        input,
                    )
                    .await
                }

                #upsert_repository_method
            }

            impl ::graphql_orm::__private::repository_write::GeneratedCompositeKeyRepository for #struct_name {
                type RepoBackend = #backend_marker;
                type Key = #key_type;
                type CreateInput = #create_input;
                type UpdateInput = #update_input;
                type WhereInput = #where_input;

                const __GOM_CREATE_FIELDS: &'static [::graphql_orm::graphql::orm::GeneratedCreateField<#create_input>] = Self::__GOM_CREATE_FIELDS;
                const __GOM_UPDATE_FIELDS: &'static [::graphql_orm::graphql::orm::GeneratedUpdateField<#update_input>] = Self::__GOM_UPDATE_FIELDS;
                const __GOM_COMPOSITE_INSERT_SQL: &'static str = #composite_insert_sql;
                const __GOM_INSERT_IF_ABSENT_SQL: &'static str = #composite_insert_if_absent_sql;
                const __GOM_SELECT_BY_KEY_SQL: &'static str = #composite_select_sql;
                const __GOM_SELECT_BY_KEY_CREATED_SQL: &'static str = #composite_select_created_sql;
                const __GOM_SELECT_BY_KEY_FOR_UPDATE_SQL: &'static str = #composite_select_for_update_sql;
                const __GOM_DELETE_BY_KEY_SQL: &'static str = #composite_delete_sql;
                const __GOM_COMPOSITE_UPDATE_PREFIX_SQL: &'static str = #composite_update_prefix_sql;
                const __GOM_COMPOSITE_UPDATE_WHERE_SQL: &'static str = #composite_update_where_sql;
                const __GOM_INSERT_COLUMNS: &'static [&'static str] = &[#(#upsert_insert_column_literals),*];
                const __GOM_INSERT_VALUES: &'static [&'static str] = &[#(#upsert_insert_value_literals),*];
                const __GOM_INSERT_IF_ABSENT_CONFLICTS: &'static [&'static str] = &[#(#insert_if_absent_conflict_literals),*];
                const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str] = &[#(#create_mutation_field_literals),*];
                const __GOM_MANAGED_VERSION_COLUMN: ::std::option::Option<&'static str> = #managed_version_column_option;
                // SQL Server can store a temporal key in a different spelling from the
                // caller's, so its hook IDs come from the stored row.
                const __GOM_EVENT_ID_FROM_STORED_ROW: bool = #mssql_composite_writes;

                fn __gom_entity_key(&self) -> Self::Key {
                    Self::__gom_entity_key(self)
                }

                fn __gom_key_values(key: &Self::Key) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                    Self::__gom_key_values(key)
                }

                fn __gom_key_from_create_input(input: &Self::CreateInput) -> Self::Key {
                    #key_type { #(#key_from_input)* }
                }

                #[allow(unused_imports, unused_variables)]
                fn __gom_insert_binds(
                    input: &Self::CreateInput,
                ) -> ::graphql_orm::Result<::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>> {
                    use ::graphql_orm::graphql::orm::SqlValue;
                    let mut bind_values: ::std::vec::Vec<SqlValue> = ::std::vec::Vec::new();
                    #(#insert_binds_repo)*
                    ::std::result::Result::Ok(bind_values)
                }

                #[allow(unused_variables)]
                fn __gom_validate_create_input(input: &Self::CreateInput) -> ::graphql_orm::Result<()> {
                    #(#repository_create_temporal_checks)*
                    ::std::result::Result::Ok(())
                }

                #[allow(unused_variables)]
                fn __gom_validate_update_input(input: &Self::UpdateInput) -> ::graphql_orm::Result<()> {
                    #(#update_input_checks)*
                    ::std::result::Result::Ok(())
                }

                #[allow(unused_mut, unused_variables)]
                fn __gom_build_update_assignments(
                    input: &Self::UpdateInput,
                ) -> ::graphql_orm::Result<(
                    ::std::vec::Vec<::std::string::String>,
                    ::std::vec::Vec<&'static str>,
                    ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>,
                )> {
                    let mut set_clauses: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                    let mut changed_fields: ::std::vec::Vec<&'static str> = ::std::vec::Vec::new();
                    let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                    #update_assignments_repo_call
                    #requote_set_clauses
                    #repository_updated_at
                    #repository_version_assignment
                    ::std::result::Result::Ok((set_clauses, changed_fields, values))
                }

                fn __gom_capture_state(&self) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::EntityState> {
                    Self::__gom_capture_entity_state(self)
                }

                fn __gom_require_version_headroom(&self) -> ::graphql_orm::Result<()> {
                    Self::__gom_require_managed_version_headroom(self)
                }

                fn __gom_validate_scalar_write_filter(filter: &Self::WhereInput) -> ::graphql_orm::Result<()> {
                    filter.__gom_require_scalar_write_filter().map_err(::graphql_orm::graphql::errors::sqlx_error_from_public)
                }

                #[allow(unused_variables)]
                fn __gom_fetch_existing_after_conflict<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    key: &'a Self::Key,
                    lookup_input: &'a Self::CreateInput,
                ) -> impl ::std::future::Future<Output = ::graphql_orm::Result<::std::option::Option<Self>>> + ::std::marker::Send + 'a {
                    #fetch_existing_after_conflict
                }

                fn __gom_queue_change<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    action: ::graphql_orm::graphql::orm::ChangeAction,
                    entity: &'a Self,
                ) -> impl ::std::future::Future<Output = ::graphql_orm::Result<()>> + ::std::marker::Send + 'a {
                    #composite_queue_change_future
                }

                #composite_queue_change_with_before
            }

            #composite_companion_source_impls

            impl ::graphql_orm::graphql::orm::MutationContextInsert<#backend_marker> for #struct_name {
                type CreateInput = #create_input;
                fn insert_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>, input: Self::CreateInput,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<Self>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_insert_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            input,
                        ),
                    )
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextInsertIfAbsent<#backend_marker> for #struct_name {
                type CreateInput = #create_input;
                fn insert_if_absent_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    input: Self::CreateInput,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::InsertIfAbsentOutcome<Self>>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_insert_if_absent_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            input,
                        ),
                    )
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextFindByKey<#backend_marker> for #struct_name {
                type Key = #key_type;
                fn find_by_key_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>, key: &'a Self::Key,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::std::option::Option<Self>>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_find_by_key_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            key,
                        ),
                    )
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextUpdateByKey<#backend_marker> for #struct_name {
                type Key = #key_type;
                type UpdateInput = #update_input;
                fn update_by_key_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    key: &'a Self::Key,
                    input: Self::UpdateInput,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::std::option::Option<Self>>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_update_by_key_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            key,
                            input,
                        ),
                    )
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextDeleteByKey<#backend_marker> for #struct_name {
                type Key = #key_type;
                fn delete_by_key_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    key: &'a Self::Key,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<bool>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_delete_by_key_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            key,
                        ),
                    )
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextBoundedUpdateWhere<#backend_marker> for #struct_name {
                type WhereInput = #where_input;
                type UpdateInput = #update_input;
                fn update_where_bounded_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    where_input: Self::WhereInput,
                    input: Self::UpdateInput,
                    limit: ::graphql_orm::graphql::orm::MutationLimit,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_update_where_bounded_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            where_input,
                            input,
                            limit,
                        ),
                    )
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextBoundedDeleteWhere<#backend_marker> for #struct_name {
                type WhereInput = #where_input;
                fn delete_where_bounded_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    where_input: Self::WhereInput,
                    limit: ::graphql_orm::graphql::orm::MutationLimit,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_delete_where_bounded_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            where_input,
                            limit,
                        ),
                    )
                }
            }

            impl ::graphql_orm::graphql::orm::MutationContextPredicateUpdate<#backend_marker> for #struct_name {
                type Key = #key_type;
                type Expected = #where_input;
                type UpdateInput = #update_input;
                fn update_if_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    key: &'a Self::Key,
                    expected: Self::Expected,
                    input: Self::UpdateInput,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::PredicateUpdateOutcome<Self>>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__composite_update_if_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            key,
                            expected,
                            input,
                        ),
                    )
                }
            }

            #upsert_trait_impl
        }
    } else {
        quote! {}
    }
}
