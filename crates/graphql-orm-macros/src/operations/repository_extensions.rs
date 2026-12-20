use super::primary_key::PrimaryKeyField;
use super::sql_binds::push_field_sql_value_tokens;
use crate::backend::{
    BackendKind, backend_delimit_identifier_path, backend_render_table_identifier_path,
};
use crate::entity::EntityMetadata;
use quote::quote;

pub(super) fn emit_managed_version_helper_methods(
    backend: BackendKind,
    managed_version_field: Option<&(syn::Ident, syn::Type, String)>,
) -> proc_macro2::TokenStream {
    if let Some((version_ident, _, version_column)) = managed_version_field {
        let quoted_version_column = backend_delimit_identifier_path(backend, version_column);
        let assignment = format!("{quoted_version_column} = {quoted_version_column} + 1");
        let guard = format!(" AND {quoted_version_column} < {}", i64::MAX);
        let expectation_prefix = format!(" AND {quoted_version_column} = ");
        quote! {
            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_assignment() -> ::std::option::Option<&'static str> {
                ::std::option::Option::Some(#assignment)
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_guard() -> &'static str {
                #guard
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_of(entity: &Self) -> ::std::option::Option<i64> {
                ::std::option::Option::Some(entity.#version_ident)
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_expectation(expected: ::std::option::Option<i64>) -> ::std::string::String {
                // An i64 literal cannot carry SQL; it keeps the bind order unchanged.
                expected
                    .map(|expected| ::std::format!("{}{expected}", #expectation_prefix))
                    .unwrap_or_default()
            }

            #[doc(hidden)]
            pub(crate) fn __gom_require_managed_version_headroom(entity: &Self) -> ::graphql_orm::Result<()> {
                if entity.#version_ident >= i64::MAX {
                    return ::std::result::Result::Err(::graphql_orm::sqlx::Error::Protocol("managed version cannot advance past i64::MAX".to_string()));
                }
                ::std::result::Result::Ok(())
            }

            /// An upsert's update branch is guarded by `version < i64::MAX`, which
            /// SQLite and PostgreSQL treat as "update nothing" rather than an error.
            /// Require the committed row to have advanced exactly once.
            #[doc(hidden)]
            pub(crate) fn __gom_require_managed_version_advanced(before: ::std::option::Option<&Self>, after: &Self) -> ::graphql_orm::Result<()> {
                if let ::std::option::Option::Some(before) = before
                    && before.#version_ident.checked_add(1) != ::std::option::Option::Some(after.#version_ident)
                {
                    return ::std::result::Result::Err(::graphql_orm::sqlx::Error::Protocol("managed version did not advance".to_string()));
                }
                ::std::result::Result::Ok(())
            }
        }
    } else {
        quote! {
            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_assignment() -> ::std::option::Option<&'static str> {
                ::std::option::Option::None
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_guard() -> &'static str {
                ""
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_of(_entity: &Self) -> ::std::option::Option<i64> {
                ::std::option::Option::None
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_expectation(_expected: ::std::option::Option<i64>) -> ::std::string::String {
                ::std::string::String::new()
            }

            #[doc(hidden)]
            pub(crate) fn __gom_require_managed_version_headroom(_entity: &Self) -> ::graphql_orm::Result<()> {
                ::std::result::Result::Ok(())
            }

            #[doc(hidden)]
            pub(crate) fn __gom_require_managed_version_advanced(_before: ::std::option::Option<&Self>, _after: &Self) -> ::graphql_orm::Result<()> {
                ::std::result::Result::Ok(())
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_cas_surface(
    backend: BackendKind,
    struct_name: &syn::Ident,
    backend_marker: &proc_macro2::TokenStream,
    table_name: &str,
    pk_column: &str,
    cas_output_columns_sql: &str,
    pk_type_ty: &syn::Type,
    where_input: &syn::Ident,
    update_input: &syn::Ident,
    version_field: Option<&(syn::Ident, syn::Type, String)>,
    update_assignments_repo_call: &proc_macro2::TokenStream,
    repository_updated_at: &proc_macro2::TokenStream,
) -> (proc_macro2::TokenStream, proc_macro2::TokenStream) {
    let (cas_helper_methods, cas_trait_impl) = if let Some((_version_ident, _, version_column)) =
        version_field
    {
        let version_column = version_column.clone();
        let cas_table_sql = backend_render_table_identifier_path(backend, table_name);
        let cas_pk_column_sql = backend_delimit_identifier_path(backend, pk_column);
        let cas_version_column_sql = backend_delimit_identifier_path(backend, &version_column);
        let version_set_lit = format!("{cas_version_column_sql} = {cas_version_column_sql} + 1");
        let requote_set_clauses = if backend == BackendKind::Mssql {
            quote! {}
        } else {
            quote! {
                let dialect = <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT;
                for (clause, column) in set_clauses.iter_mut().zip(changed_fields.iter()).skip(1) {
                    let rhs = clause.split_once('=').map(|(_, rhs)| rhs.trim()).unwrap_or("?");
                    *clause = ::std::format!(
                        "{} = {rhs}",
                        ::graphql_orm::graphql::orm::SqlDialect::quote_identifier_path(&dialect, column)
                    );
                }
            }
        };
        (
            quote! {
                /// Atomically update this versioned entity when all typed expectations match.
                #[allow(clippy::ptr_arg)]
                pub async fn compare_and_swap(
                    db: &::graphql_orm::db::Database<#backend_marker>,
                    id: &#pk_type_ty,
                    expected_version: i64,
                    expected: #where_input,
                    input: #update_input,
                ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::ConditionalUpdateOutcome<Self>> {
                    ::graphql_orm::__private::repository_write::__compare_and_swap::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        db,
                        id,
                        expected_version,
                        expected,
                        input,
                    )
                    .await
                }
            },
            quote! {
                impl ::graphql_orm::__private::repository_write::GeneratedCompareAndSwapRepository for #struct_name {
                    const __GOM_CAS_VERSION_COLUMN: &'static str = #version_column;
                    const __GOM_CAS_TABLE_SQL: &'static str = #cas_table_sql;
                    const __GOM_CAS_PK_COLUMN_SQL: &'static str = #cas_pk_column_sql;
                    const __GOM_CAS_VERSION_COLUMN_SQL: &'static str = #cas_version_column_sql;
                    const __GOM_CAS_OUTPUT_COLUMNS_SQL: &'static str = #cas_output_columns_sql;

                    #[allow(unused_mut, unused_variables)]
                    fn __gom_cas_build_assignments(
                        input: &Self::UpdateInput,
                    ) -> ::graphql_orm::Result<(
                        ::std::vec::Vec<::std::string::String>,
                        ::std::vec::Vec<&'static str>,
                        ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>,
                    )> {
                        let mut set_clauses = ::std::vec![::std::string::String::from(#version_set_lit)];
                        let mut changed_fields = ::std::vec![#version_column];
                        let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                        #update_assignments_repo_call
                        #requote_set_clauses
                        #repository_updated_at
                        ::std::result::Result::Ok((set_clauses, changed_fields, values))
                    }
                }

                impl ::graphql_orm::graphql::orm::MutationContextCompareAndSwap<#backend_marker> for #struct_name {
                    type Id = #pk_type_ty;
                    type Expected = #where_input;
                    type UpdateInput = #update_input;

                    fn compare_and_swap_in_mutation_context<'a>(
                        hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                        id: &'a Self::Id,
                        expected_version: i64,
                        expected: Self::Expected,
                        input: Self::UpdateInput,
                    ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::ConditionalUpdateOutcome<Self>>> {
                        ::std::boxed::Box::pin(
                            ::graphql_orm::__private::repository_write::__compare_and_swap_in_context::<Self, #backend_marker>(
                                ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                                hook_ctx,
                                id,
                                expected_version,
                                expected,
                                input,
                            ),
                        )
                    }
                }
            },
        )
    } else {
        (quote! {}, quote! {})
    };
    (cas_helper_methods, cas_trait_impl)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_search_maintenance(
    backend: BackendKind,
    backend_marker: &proc_macro2::TokenStream,
    pk_type_ty: &syn::Type,
    has_search: bool,
    schema_policy_read_only: bool,
    has_composite_primary_key: bool,
) -> (proc_macro2::TokenStream, bool) {
    let search_rebuild_methods = if has_search
        && backend != BackendKind::Mssql
        && !schema_policy_read_only
        && !has_composite_primary_key
    {
        quote! {
            pub async fn rebuild_search_index(
                db: &::graphql_orm::db::Database<#backend_marker>,
            ) -> ::graphql_orm::Result<()> {
                ::graphql_orm::__private::repository_write::__rebuild_search_index::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                )
                .await
            }

            pub async fn rebuild_search_document(
                db: &::graphql_orm::db::Database<#backend_marker>,
                id: &#pk_type_ty,
            ) -> ::graphql_orm::Result<()> {
                ::graphql_orm::__private::repository_write::__rebuild_search_document::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    Self::__gom_key_values(id),
                )
                .await
            }
        }
    } else {
        quote! {}
    };
    let has_search_write_maintenance = has_search && backend != BackendKind::Mssql;
    (search_rebuild_methods, has_search_write_maintenance)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_queue_changed_event_method(
    backend_marker: &proc_macro2::TokenStream,
    changed_event: &syn::Ident,
    entity_name_lit: &str,
    event_expr: proc_macro2::TokenStream,
    source_id_expr: proc_macro2::TokenStream,
    has_search_write_maintenance: bool,
    has_propagation: bool,
    is_repository_entity: bool,
    changed_replay: bool,
    changed_companions: &[(syn::Path, proc_macro2::Span)],
) -> proc_macro2::TokenStream {
    let has_companions = !changed_companions.is_empty();
    let needs_with_before = has_propagation || has_companions;
    let queue_direct = if is_repository_entity {
        quote! {
            hook_ctx.queue_event(#event_expr);
        }
    } else {
        let publish_replay = if changed_replay {
            quote! { ::std::option::Option::Some(Self::__gom_publish_changed_replay) }
        } else {
            quote! { ::std::option::Option::None }
        };
        quote! {
            let event = #event_expr;
            ::graphql_orm::__private::repository_write::__queue_direct_changed_event::<
                #backend_marker,
                #changed_event,
            >(
                ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                hook_ctx,
                action,
                event,
                Self::__gom_subscription_key_values(entity),
                |event| event.entity = ::std::option::Option::None,
                #publish_replay,
                Self::__GOM_PRIVATE_SOURCE,
            );
        }
    };
    if !has_search_write_maintenance && !needs_with_before {
        quote! {
            #[doc(hidden)]
            #[allow(unused_variables)]
            fn __gom_queue_changed_event(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                entity: &Self,
            ) -> ::graphql_orm::Result<()> {
                #queue_direct
                ::std::result::Result::Ok(())
            }
        }
    } else {
        let search_step = if has_search_write_maintenance {
            quote! {
                ::graphql_orm::__private::repository_write::__maintain_search_document_on::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    action,
                    entity,
                )
                .await?;
            }
        } else {
            quote! {}
        };
        let propagate_step = if has_propagation {
            quote! {
                let source_id = #source_id_expr;
                let mut visited = ::graphql_orm::__private::repository_write::__origin_propagation_visited(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    #entity_name_lit,
                    &Self::__gom_subscription_key_values(entity),
                    &source_id,
                )?;
                Self::__gom_propagate_changed_event(
                    hook_ctx,
                    action,
                    entity,
                    deleted_image,
                    #entity_name_lit,
                    &source_id,
                    ::std::vec::Vec::new(),
                    &mut visited,
                    &[],
                    false,
                    request,
                )
                .await?;
                Self::__gom_propagate_relation_transitions(
                    hook_ctx,
                    action,
                    before,
                    entity,
                    #entity_name_lit,
                    &source_id,
                    &mut visited,
                    false,
                    request,
                )
                .await?;
            }
        } else {
            quote! {}
        };
        let companion_steps: Vec<proc_macro2::TokenStream> = changed_companions
            .iter()
            .map(|(companion_path, _)| {
                quote! {
                    ::graphql_orm::__private::repository_write::__queue_companion_changed::<
                        Self,
                        #companion_path,
                        #backend_marker,
                    >(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        hook_ctx,
                        action,
                        before,
                        entity,
                        changed_columns,
                    )
                    .await?;
                }
            })
            .collect();
        let with_before = if needs_with_before {
            quote! {
                #[doc(hidden)]
                #[allow(unused_variables)]
                async fn __gom_queue_changed_event_with_before(
                    hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    action: ::graphql_orm::graphql::orm::ChangeAction,
                    before: ::std::option::Option<&Self>,
                    entity: &Self,
                    changed_columns: ::std::option::Option<&[&'static str]>,
                    request: ::std::option::Option<&::graphql_orm::async_graphql::Context<'_>>,
                ) -> ::graphql_orm::Result<()> {
                    // On delete, the before slot is exclusively for private
                    // authorization. Keep the original companion and transition inputs.
                    let (before, deleted_image) = if action == ::graphql_orm::graphql::orm::ChangeAction::Deleted {
                        (::std::option::Option::None, before)
                    } else {
                        (before, ::std::option::Option::None)
                    };
                    #search_step
                    #queue_direct
                    #propagate_step
                    #(#companion_steps)*
                    ::std::result::Result::Ok(())
                }
            }
        } else {
            quote! {}
        };
        let queue_body = if needs_with_before {
            quote! {
                Self::__gom_queue_changed_event_with_before(
                    hook_ctx,
                    action,
                    ::std::option::Option::None,
                    entity,
                    ::std::option::Option::None,
                    ::std::option::Option::None,
                )
                .await
            }
        } else {
            quote! {
                #search_step
                #queue_direct
                ::std::result::Result::Ok(())
            }
        };
        quote! {
            #[doc(hidden)]
            #[allow(unused_variables)]
            async fn __gom_queue_changed_event(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                entity: &Self,
            ) -> ::graphql_orm::Result<()> {
                #queue_body
            }
            #with_before
        }
    }
}

/// Emit the source-side `__ChangedCompanionSource` implementation and
/// compile-time table/primary-key compatibility checks for declared
/// `changed_companions`.
pub(super) fn emit_changed_companion_source_impls(
    struct_name: &syn::Ident,
    changed_companions: &[(syn::Path, proc_macro2::Span)],
    primary_key_fields: &[PrimaryKeyField],
    managed_version: Option<&str>,
    implicit_clock: bool,
) -> proc_macro2::TokenStream {
    if changed_companions.is_empty() {
        return quote! {};
    }
    let pk_types = primary_key_fields.iter().map(|field| &field.field_type);
    let automatic_columns = managed_version
        .into_iter()
        .chain(implicit_clock.then_some("updated_at"));
    let assertions = changed_companions.iter().map(|(companion_path, _)| {
        quote! {
            const _: () = {
                ::graphql_orm::graphql::orm::assert_changed_companion_compatible(
                    stringify!(#struct_name),
                    <#struct_name as ::graphql_orm::graphql::orm::DatabaseEntity>::TABLE_NAME,
                    <#struct_name as ::graphql_orm::graphql::orm::DatabaseEntity>::PRIMARY_KEYS,
                    stringify!(#companion_path),
                    <#companion_path as ::graphql_orm::graphql::orm::DatabaseEntity>::TABLE_NAME,
                    <#companion_path as ::graphql_orm::graphql::orm::DatabaseEntity>::PRIMARY_KEYS,
                );
            };
        }
    });
    quote! {
        impl ::graphql_orm::graphql::subscriptions::__ChangedCompanionSource for #struct_name {
            type PrimaryKey = (#(#pk_types,)*);
            const AUTOMATIC_COLUMNS: &'static [&'static str] = &[#(#automatic_columns),*];

            fn __gom_companion_source_key_values(
                &self,
            ) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                Self::__gom_subscription_key_values(self)
            }
        }
        #(#assertions)*
    }
}

/// Override of a generated repository trait's before-image queue method, for
/// an entity whose updates can move a propagated relation or notify same-table
/// companion projections.
pub(super) fn queue_change_with_before_override(
    has_propagation: bool,
    has_companions: bool,
    backend_marker: &proc_macro2::TokenStream,
    method: proc_macro2::TokenStream,
    note_method: Option<proc_macro2::TokenStream>,
) -> proc_macro2::TokenStream {
    if !has_propagation && !has_companions {
        return quote! {};
    }
    let note_override = note_method.map(|note_method| {
        quote! {
            fn #note_method(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                before: ::std::option::Option<&Self>,
                after: ::std::option::Option<&Self>,
                changed_columns: ::std::option::Option<&[&'static str]>,
            ) -> ::graphql_orm::Result<()> {
                <Self as ::graphql_orm::graphql::orm::GeneratedWriteConfig>::__gom_note_relation_write(hook_ctx, action, before, after, changed_columns)
            }
        }
    });
    quote! {
        #note_override

        fn #method<'a>(
            hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
            action: ::graphql_orm::graphql::orm::ChangeAction,
            before: ::std::option::Option<&'a Self>,
            entity: &'a Self,
            changed_columns: ::std::option::Option<&'a [&'static str]>,
        ) -> impl ::std::future::Future<Output = ::graphql_orm::Result<()>> + ::std::marker::Send + 'a {
            Self::__gom_queue_changed_event_with_before(
                hook_ctx,
                action,
                before,
                entity,
                changed_columns,
                ::std::option::Option::None,
            )
        }
    }
}

pub(super) fn queue_changed_event_future_expr(
    queue_changed_event_is_async: bool,
    hook_ctx_expr: proc_macro2::TokenStream,
    action_expr: proc_macro2::TokenStream,
    entity_expr: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    if queue_changed_event_is_async {
        quote! { Self::__gom_queue_changed_event(#hook_ctx_expr, #action_expr, #entity_expr) }
    } else {
        quote! { ::std::future::ready(Self::__gom_queue_changed_event(#hook_ctx_expr, #action_expr, #entity_expr)) }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_retention_surface(
    backend: BackendKind,
    struct_name: &syn::Ident,
    backend_marker: &proc_macro2::TokenStream,
    where_input: &syn::Ident,
    entity_meta: &EntityMetadata,
    primary_key_fields: &[PrimaryKeyField],
    has_composite_primary_key: bool,
    pk_field: &syn::Ident,
    pk_is_bytes: bool,
    queue_changed_event_is_async: bool,
    has_propagation: bool,
) -> proc_macro2::TokenStream {
    let retention_event_id_values = primary_key_fields
        .iter()
        .map(|field| {
            let field_name = &field.field_name;
            push_field_sql_value_tokens(
                backend,
                struct_name,
                quote! { self.#field_name.clone() },
                &field.field_type,
                &field.meta,
                quote! { ::graphql_orm::sqlx::Error },
            )
        })
        .collect::<Vec<_>>();
    let retention_event_id = if has_composite_primary_key {
        quote! {{
            let mut bind_values = ::std::vec::Vec::new();
            #(#retention_event_id_values)*
            ::graphql_orm::graphql::orm::composite_key_id(&bind_values)
        }}
    } else if pk_is_bytes {
        quote! { ::graphql_orm::graphql::orm::binary_key_id(&self.#pk_field) }
    } else {
        quote! { self.#pk_field.to_string() }
    };
    // A mutable hook can change the filter result without changing its count.
    let retention_queue_future = if has_propagation {
        quote! { async move {
            let image = (_exact && Self::__GOM_PRIVATE_SOURCE && hook_ctx.database()?.mutation_hook().is_none()).then_some(entity);
            Self::__gom_queue_changed_event_with_before(
                hook_ctx, ::graphql_orm::graphql::orm::ChangeAction::Deleted,
                image, entity, ::std::option::Option::None, ::std::option::Option::None,
            ).await
        } }
    } else {
        queue_changed_event_future_expr(
            queue_changed_event_is_async,
            quote! { hook_ctx },
            quote! { ::graphql_orm::graphql::orm::ChangeAction::Deleted },
            quote! { entity },
        )
    };
    if entity_meta.retention_policy.is_some() {
        quote! {
            impl ::graphql_orm::graphql::orm::RetentionPurge<#backend_marker> for #struct_name {
                type Filter = #where_input;

                fn retention_event_id(&self) -> ::std::string::String {
                    #retention_event_id
                }

                fn retention_queue_changed_event<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    entity: &'a Self,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                    <Self as ::graphql_orm::graphql::orm::RetentionPurge<#backend_marker>>::retention_queue_verified(hook_ctx, entity, false)
                }
                fn retention_queue_verified<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    entity: &'a Self,
                    _exact: bool,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                    ::std::boxed::Box::pin(#retention_queue_future)
                }
            }
        }
    } else {
        quote! {}
    }
}

pub(super) struct SetDeleteAndBoundedEmission {
    pub(super) set_delete_model_impl: proc_macro2::TokenStream,
    pub(super) single_bounded_repository_methods: proc_macro2::TokenStream,
    pub(super) single_bounded_trait_impls: proc_macro2::TokenStream,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_set_delete_and_bounded_surfaces(
    struct_name: &syn::Ident,
    backend_marker: &proc_macro2::TokenStream,
    key_type: &syn::Ident,
    where_input: &syn::Ident,
    update_input: &syn::Ident,
    entity_meta: &EntityMetadata,
    generates_standard_write_surface: bool,
    composite_repository_mutations: bool,
    has_composite_primary_key: bool,
    schema_policy_read_only: bool,
    pk_id_for_entity: &proc_macro2::TokenStream,
    queue_changed_event_is_async: bool,
    has_propagation: bool,
) -> SetDeleteAndBoundedEmission {
    // Set delete revalidated the selected rows after all mutable hooks.
    let set_delete_queue_future = if has_propagation {
        quote! { async move {
            let image = _exact.then_some(self);
            Self::__gom_queue_changed_event_with_before(
                hook_ctx, ::graphql_orm::graphql::orm::ChangeAction::Deleted,
                image, self, ::std::option::Option::None, ::std::option::Option::None,
            ).await
        } }
    } else {
        queue_changed_event_future_expr(
            queue_changed_event_is_async,
            quote! { hook_ctx },
            quote! { ::graphql_orm::graphql::orm::ChangeAction::Deleted },
            quote! { self },
        )
    };
    let set_delete_model_impl = if (generates_standard_write_surface
        || composite_repository_mutations)
        && !entity_meta.dependent_deletes
    {
        let event_id = if has_composite_primary_key {
            quote! { Self::__gom_event_id(&Self::__gom_entity_key(entity)) }
        } else {
            pk_id_for_entity.clone()
        };
        quote! {
            impl ::graphql_orm::graphql::orm::SetDeleteModel<#backend_marker> for #struct_name {
                type Key = #key_type;
                type WhereInput = #where_input;

                fn set_delete_validate_filter(filter: &Self::WhereInput) -> ::graphql_orm::Result<()> {
                    filter.__gom_require_scalar_write_filter().map_err(::graphql_orm::graphql::errors::sqlx_error_from_public)
                }
                fn set_delete_key_values(key: &Self::Key) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                    Self::__gom_key_values(key)
                }
                fn set_delete_row_key_values(&self) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                    Self::__gom_subscription_key_values(self)
                }
                fn set_delete_event_id(&self) -> ::std::string::String {
                    let entity = self;
                    #event_id
                }
                fn set_delete_queue_change<'a>(
                    &'a self,
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                    <Self as ::graphql_orm::graphql::orm::SetDeleteModel<#backend_marker>>::set_delete_queue_verified(self, hook_ctx, false)
                }
                fn set_delete_queue_verified<'a>(
                    &'a self,
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    _exact: bool,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                    ::std::boxed::Box::pin(#set_delete_queue_future)
                }
            }
        }
    } else {
        quote! {}
    };

    let single_bounded_repository_methods = if !has_composite_primary_key
        && !schema_policy_read_only
        && !entity_meta.append_only
    {
        quote! {
            pub async fn update_where_bounded(
                db: &::graphql_orm::db::Database<#backend_marker>, where_input: #where_input,
                input: #update_input, limit: ::graphql_orm::graphql::orm::MutationLimit,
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
                db: &::graphql_orm::db::Database<#backend_marker>, where_input: #where_input,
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
        }
    } else {
        quote! {}
    };

    let single_bounded_trait_impls = if !has_composite_primary_key
        && !schema_policy_read_only
        && !entity_meta.append_only
    {
        quote! {
            impl ::graphql_orm::graphql::orm::MutationContextBoundedUpdateWhere<#backend_marker> for #struct_name {
                type WhereInput = #where_input;
                type UpdateInput = #update_input;
                fn update_where_bounded_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    where_input: Self::WhereInput, input: Self::UpdateInput,
                    limit: ::graphql_orm::graphql::orm::MutationLimit,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__update_where_bounded_in_context::<Self, #backend_marker>(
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
                    where_input: Self::WhereInput, limit: ::graphql_orm::graphql::orm::MutationLimit,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome>> {
                    ::std::boxed::Box::pin(
                        ::graphql_orm::__private::repository_write::__delete_where_bounded_in_context::<Self, #backend_marker>(
                            ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                            context,
                            where_input,
                            limit,
                        ),
                    )
                }
            }
        }
    } else {
        quote! {}
    };
    SetDeleteAndBoundedEmission {
        set_delete_model_impl,
        single_bounded_repository_methods,
        single_bounded_trait_impls,
    }
}
