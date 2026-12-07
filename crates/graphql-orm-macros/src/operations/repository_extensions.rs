use super::primary_key::PrimaryKeyField;
use super::sql_binds::push_create_input_sql_value_tokens;
use crate::backend::BackendKind;
use crate::entity::EntityMetadata;
use quote::quote;

pub(super) fn emit_managed_version_helper_methods(
    backend_marker: &proc_macro2::TokenStream,
    managed_version_field: Option<&(syn::Ident, syn::Type, String)>,
) -> proc_macro2::TokenStream {
    if let Some((version_ident, _, version_column)) = managed_version_field {
        quote! {
            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_assignment() -> ::std::option::Option<::std::string::String> {
                use ::graphql_orm::graphql::orm::{OrmBackend, SqlDialect};
                let dialect = <#backend_marker as OrmBackend>::DIALECT;
                let column = dialect.quote_identifier_path(#version_column);
                ::std::option::Option::Some(::std::format!("{column} = {column} + 1"))
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_guard() -> ::std::string::String {
                use ::graphql_orm::graphql::orm::{OrmBackend, SqlDialect};
                let dialect = <#backend_marker as OrmBackend>::DIALECT;
                ::std::format!(" AND {} < {}", dialect.quote_identifier_path(#version_column), i64::MAX)
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_of(entity: &Self) -> ::std::option::Option<i64> {
                ::std::option::Option::Some(entity.#version_ident)
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_expectation(expected: ::std::option::Option<i64>) -> ::std::string::String {
                use ::graphql_orm::graphql::orm::{OrmBackend, SqlDialect};
                let dialect = <#backend_marker as OrmBackend>::DIALECT;
                // An i64 literal cannot carry SQL; it keeps the bind order unchanged.
                expected
                    .map(|expected| ::std::format!(" AND {} = {expected}", dialect.quote_identifier_path(#version_column)))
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
            pub(crate) fn __gom_managed_version_assignment() -> ::std::option::Option<::std::string::String> {
                ::std::option::Option::None
            }

            #[doc(hidden)]
            pub(crate) fn __gom_managed_version_guard() -> ::std::string::String {
                ::std::string::String::new()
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
    struct_name: &syn::Ident,
    backend_marker: &proc_macro2::TokenStream,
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
        (
            quote! {
                #[doc(hidden)]
                async fn __gom_compare_and_swap_with_mutation_context<'a>(
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    id: &#pk_type_ty,
                    expected_version: i64,
                    expected: #where_input,
                    input: #update_input,
                ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::ConditionalUpdateOutcome<Self>> {
                    ::graphql_orm::__private::repository_write::__compare_and_swap_in_context::<Self, #backend_marker>(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        hook_ctx,
                        id,
                        expected_version,
                        expected,
                        input,
                    )
                    .await
                }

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

                    #[allow(unused_mut, unused_variables)]
                    fn __gom_cas_build_assignments(
                        input: &Self::UpdateInput,
                    ) -> ::graphql_orm::Result<(
                        ::std::vec::Vec<::std::string::String>,
                        ::std::vec::Vec<&'static str>,
                        ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>,
                    )> {
                        use ::graphql_orm::graphql::orm::{OrmBackend, SqlDialect, SqlValue};
                        let dialect = <#backend_marker as OrmBackend>::DIALECT;
                        let quoted_version_column = dialect.quote_identifier_path(#version_column);
                        let mut set_clauses = ::std::vec![::std::format!("{quoted_version_column} = {quoted_version_column} + 1")];
                        let mut changed_fields = ::std::vec![#version_column];
                        let mut values: ::std::vec::Vec<SqlValue> = ::std::vec::Vec::new();
                        #update_assignments_repo_call
                        for (clause, column) in set_clauses.iter_mut().zip(changed_fields.iter()) {
                            let rhs = clause.split_once('=').map(|(_, rhs)| rhs.trim()).unwrap_or("?");
                            *clause = ::std::format!("{} = {rhs}", dialect.quote_identifier_path(column));
                        }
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
                        ::std::boxed::Box::pin(async move {
                            Self::__gom_compare_and_swap_with_mutation_context(
                                hook_ctx, id, expected_version, expected, input,
                            ).await
                        })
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
    entity_name_lit: &str,
    has_search: bool,
    schema_policy_read_only: bool,
    has_composite_primary_key: bool,
) -> (proc_macro2::TokenStream, proc_macro2::TokenStream) {
    let rebuild_rls_guard = if backend == BackendKind::Postgres {
        quote! { hook_ctx.execute("SET LOCAL row_security = off", &[]).await?; }
    } else {
        quote! {}
    };
    let rebuild_document_read = if backend == BackendKind::Postgres {
        quote! {
            let mut read_tx = db.pool().begin().await?;
            ::graphql_orm::sqlx::query("SET LOCAL row_security = off")
                .execute(&mut *read_tx).await?;
            let entity = query.fetch_one_on(&mut *read_tx).await?;
            read_tx.commit().await?;
            entity
        }
    } else {
        quote! { query.fetch_one(db).await? }
    };
    let search_rebuild_methods = if has_search
        && backend != BackendKind::Mssql
        && !schema_policy_read_only
        && !has_composite_primary_key
    {
        quote! {
            pub async fn rebuild_search_index(
                db: &::graphql_orm::db::Database<#backend_marker>,
            ) -> ::graphql_orm::Result<()> {
                let ::std::option::Option::Some(index) = <Self as ::graphql_orm::graphql::orm::DatabaseSearchSchema>::search_index() else {
                    return ::std::result::Result::Ok(());
                };
                if !index.enabled {
                    return ::std::result::Result::Ok(());
                }
                let mut hook_ctx = ::graphql_orm::graphql::orm::MutationContext::<#backend_marker>::begin(
                    db,
                    ::graphql_orm::graphql::orm::TransactionMode::Default,
                ).await?;
                #rebuild_rls_guard
                let rows = ::graphql_orm::graphql::orm::EntityQuery::<Self, #backend_marker>::new()
                    .fetch_all_in_transaction(&mut hook_ctx)
                    .await?;
                for entity in &rows {
                    let document = <Self as ::graphql_orm::graphql::orm::SearchableEntity>::search_document(entity);
                    ::graphql_orm::graphql::orm::upsert_search_document_on::<#backend_marker>(
                        &mut hook_ctx,
                        index,
                        &document,
                    ).await?;
                }
                hook_ctx.commit_and_emit().await?;
                ::std::result::Result::Ok(())
            }

            pub async fn rebuild_search_document(
                db: &::graphql_orm::db::Database<#backend_marker>,
                id: &#pk_type_ty,
            ) -> ::graphql_orm::Result<()> {
                let ::std::option::Option::Some(index) = <Self as ::graphql_orm::graphql::orm::DatabaseSearchSchema>::search_index() else {
                    return ::std::result::Result::Ok(());
                };
                if !index.enabled {
                    return ::std::result::Result::Ok(());
                }
                db.ensure_entity_access(::std::option::Option::None, #entity_name_lit,
                    <Self as ::graphql_orm::graphql::orm::Entity>::metadata().read_policy,
                    ::graphql_orm::graphql::orm::EntityAccessKind::Read,
                    ::graphql_orm::graphql::orm::EntityAccessSurface::Repository,
                ).await.map_err(::graphql_orm::graphql::errors::sqlx_error_from_graphql)?;
                let query = ::graphql_orm::graphql::orm::with_repository_read_visibility(
                    db,
                    ::graphql_orm::graphql::orm::EntityQuery::<Self, #backend_marker>::new()
                        .where_values(&Self::__gom_key_where_clause(), Self::__gom_key_values(id)),
                ).await?;
                // The short guarded read finishes before host callbacks, which may
                // query through a one-connection pool. They authorize the exact
                // fetched row used for the document; the later index write is separate.
                let entity = { #rebuild_document_read };
                let ::std::option::Option::Some(entity) = entity else {
                    return ::std::result::Result::Ok(());
                };
                if !db.can_read_row(::std::option::Option::None, #entity_name_lit,
                    <Self as ::graphql_orm::graphql::orm::Entity>::metadata().read_policy,
                    ::graphql_orm::graphql::orm::EntityAccessSurface::Repository,
                    &entity as &(dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync),
                ).await.map_err(::graphql_orm::graphql::errors::sqlx_error_from_graphql)? {
                    return ::std::result::Result::Ok(());
                }
                for field in <Self as ::graphql_orm::graphql::orm::Entity>::repository_field_policies() {
                    db.ensure_repository_readable_field(::std::option::Option::None, #entity_name_lit,
                        field.api_name, field.read_policy,
                        ::std::option::Option::Some(&entity as &(dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync)),
                    ).await.map_err(::graphql_orm::graphql::errors::sqlx_error_from_public)?;
                }
                let document = <Self as ::graphql_orm::graphql::orm::SearchableEntity>::search_document(&entity);
                let mut hook_ctx = ::graphql_orm::graphql::orm::MutationContext::<#backend_marker>::begin(
                    db,
                    ::graphql_orm::graphql::orm::TransactionMode::Default,
                ).await?;
                #rebuild_rls_guard
                ::graphql_orm::graphql::orm::upsert_search_document_on::<#backend_marker>(
                    &mut hook_ctx,
                    index,
                    &document,
                ).await?;
                hook_ctx.commit_and_emit().await?;
                ::std::result::Result::Ok(())
            }
        }
    } else {
        quote! {}
    };
    let search_write_maintenance = if has_search && backend != BackendKind::Mssql {
        quote! {
            if let ::std::option::Option::Some(index) = <Self as ::graphql_orm::graphql::orm::DatabaseSearchSchema>::search_index() {
                if index.enabled {
                    match action {
                        ::graphql_orm::graphql::orm::ChangeAction::Deleted => {
                            let key = <Self as ::graphql_orm::graphql::orm::SearchableEntity>::search_key(entity);
                            ::graphql_orm::graphql::orm::delete_search_document_on::<#backend_marker>(
                                hook_ctx,
                                index,
                                &key,
                            ).await?;
                        }
                        ::graphql_orm::graphql::orm::ChangeAction::Created
                        | ::graphql_orm::graphql::orm::ChangeAction::Updated => {
                            let document = <Self as ::graphql_orm::graphql::orm::SearchableEntity>::search_document(entity);
                            ::graphql_orm::graphql::orm::upsert_search_document_on::<#backend_marker>(
                                hook_ctx,
                                index,
                                &document,
                            ).await?;
                        }
                    }
                }
            }
        }
    } else {
        quote! {}
    };
    (search_rebuild_methods, search_write_maintenance)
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
) -> proc_macro2::TokenStream {
    let retention_event_id_values = primary_key_fields
        .iter()
        .map(|field| {
            let field_name = &field.field_name;
            push_create_input_sql_value_tokens(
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
                    ::std::boxed::Box::pin(async move {
                        Self::__gom_queue_changed_event(
                            hook_ctx,
                            ::graphql_orm::graphql::orm::ChangeAction::Deleted,
                            entity,
                        ).await
                    })
                }
            }
        }
    } else {
        quote! {}
    }
}

pub(super) struct SetDeleteAndBoundedEmission {
    pub(super) set_delete_model_impl: proc_macro2::TokenStream,
    pub(super) single_bounded_helper_methods: proc_macro2::TokenStream,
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
) -> SetDeleteAndBoundedEmission {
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
                    ::std::boxed::Box::pin(Self::__gom_queue_changed_event(hook_ctx, ::graphql_orm::graphql::orm::ChangeAction::Deleted, ::std::option::Option::Some(self)))
                }
            }
        }
    } else {
        quote! {}
    };

    let single_bounded_helper_methods = if !has_composite_primary_key
        && !schema_policy_read_only
        && !entity_meta.append_only
    {
        quote! {
            #[doc(hidden)]
            async fn __gom_update_where_bounded_with_mutation_context(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                where_input: #where_input,
                input: #update_input,
                limit: ::graphql_orm::graphql::orm::MutationLimit,
            ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome> {
                ::graphql_orm::__private::repository_write::__update_where_bounded_in_context::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    where_input,
                    input,
                    limit,
                )
                .await
            }

            #[doc(hidden)]
            async fn __gom_delete_where_bounded_with_mutation_context(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                where_input: #where_input,
                limit: ::graphql_orm::graphql::orm::MutationLimit,
            ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome> {
                ::graphql_orm::__private::repository_write::__delete_where_bounded_in_context::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    where_input,
                    limit,
                )
                .await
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
                    ::std::boxed::Box::pin(async move { Self::__gom_update_where_bounded_with_mutation_context(context, where_input, input, limit).await })
                }
            }
            impl ::graphql_orm::graphql::orm::MutationContextBoundedDeleteWhere<#backend_marker> for #struct_name {
                type WhereInput = #where_input;
                fn delete_where_bounded_in_mutation_context<'a>(
                    context: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    where_input: Self::WhereInput, limit: ::graphql_orm::graphql::orm::MutationLimit,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::graphql_orm::graphql::orm::BoundedMutationOutcome>> {
                    ::std::boxed::Box::pin(async move { Self::__gom_delete_where_bounded_with_mutation_context(context, where_input, limit).await })
                }
            }
        }
    } else {
        quote! {}
    };
    SetDeleteAndBoundedEmission {
        set_delete_model_impl,
        single_bounded_helper_methods,
        single_bounded_repository_methods,
        single_bounded_trait_impls,
    }
}
