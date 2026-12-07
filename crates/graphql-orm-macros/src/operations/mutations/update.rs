use super::{Hook, admit_request, admitted_request, write_entity};
use crate::dependent_deletes::Boundary;
use crate::entity::UpdateAssuranceMetadata;

use proc_macro2::TokenStream;
use quote::quote;

pub(in crate::operations) struct UpdateInput<'a> {
    pub(in crate::operations) update_input_str: &'a str,
    pub(in crate::operations) field_case_rule: &'a str,
    pub(in crate::operations) graphql_update_input: &'a syn::Ident,
    pub(in crate::operations) graphql_update_input_fields: &'a [TokenStream],
    pub(in crate::operations) update_input: &'a syn::Ident,
    pub(in crate::operations) update_input_from_graphql_fields: &'a [TokenStream],
    pub(in crate::operations) update_operation_description: &'a str,
    pub(in crate::operations) update_mutation_name: &'a str,
    pub(in crate::operations) update_requires_scopes: &'a TokenStream,
    pub(in crate::operations) authenticated_directive: &'a TokenStream,
    pub(in crate::operations) id_arg_name: &'a str,
    pub(in crate::operations) id_arg_description: &'a str,
    pub(in crate::operations) pk_type: &'a TokenStream,
    pub(in crate::operations) input_arg_name: &'a str,
    pub(in crate::operations) input_arg_description: &'a str,
    pub(in crate::operations) expected_version_param: &'a TokenStream,
    pub(in crate::operations) result_type: &'a syn::Ident,
    pub(in crate::operations) expected_version_binding: &'a TokenStream,
    pub(in crate::operations) update_scope_arguments: &'a TokenStream,
    /// Declared conditional assurance selector (#851), if any.
    pub(in crate::operations) update_assurance: Option<&'a UpdateAssuranceMetadata>,
    pub(in crate::operations) dependent_deletes: bool,
    pub(in crate::operations) backend_marker: &'a TokenStream,
    pub(in crate::operations) entity_name_lit: &'a str,
    pub(in crate::operations) struct_name: &'a syn::Ident,
    pub(in crate::operations) mutations_struct: &'a syn::Ident,
    pub(in crate::operations) update_client_supplied: &'a TokenStream,
    pub(in crate::operations) unsigned_checks: &'a TokenStream,
    pub(in crate::operations) sql_dialect: &'a TokenStream,
    pub(in crate::operations) pk_bind_value: &'a TokenStream,
    pub(in crate::operations) update_policy_checks: &'a [TokenStream],
    pub(in crate::operations) update_assignments_graphql_call: &'a TokenStream,
    pub(in crate::operations) updated_at_assignment: &'a TokenStream,
    pub(in crate::operations) version_assignment: &'a TokenStream,
    pub(in crate::operations) pk_id_for_current: &'a TokenStream,
    pub(in crate::operations) sql_table_name: &'a str,
    pub(in crate::operations) graphql_post_image_check: &'a TokenStream,
    pub(in crate::operations) pk_id_for_entity: &'a TokenStream,
    pub(in crate::operations) notify_on_updated: &'a TokenStream,
    pub(in crate::operations) mutation_output_release: &'a TokenStream,
    pub(in crate::operations) update_many_operation_description: &'a str,
    pub(in crate::operations) update_many_mutation_name: &'a str,
    /// Clears principal-bound columns from the input after the transform.
    pub(in crate::operations) principal_key_update_reset: &'a TokenStream,
    pub(in crate::operations) update_many_requires_scopes: &'a TokenStream,
    pub(in crate::operations) where_arg_name: &'a str,
    pub(in crate::operations) where_arg_description: &'a str,
    pub(in crate::operations) where_input: &'a syn::Ident,
    pub(in crate::operations) update_many_result_type: &'a syn::Ident,
    pub(in crate::operations) update_many_scope_arguments: &'a TokenStream,
    pub(in crate::operations) notify_bulk_updated: &'a TokenStream,
    pub(in crate::operations) generates_public_update: bool,
    pub(in crate::operations) transient_argument: &'a TokenStream,
    pub(in crate::operations) transient_default_check: &'a TokenStream,
    pub(in crate::operations) transient_store: &'a TokenStream,
    pub(in crate::operations) has_transient_input: bool,
}

pub(in crate::operations) fn update(
    input: UpdateInput<'_>,
) -> (TokenStream, TokenStream, TokenStream, TokenStream) {
    let UpdateInput {
        update_input_str,
        field_case_rule,
        graphql_update_input,
        graphql_update_input_fields,
        update_input,
        update_input_from_graphql_fields,
        update_operation_description,
        update_mutation_name,
        update_requires_scopes,
        authenticated_directive,
        id_arg_name,
        id_arg_description,
        pk_type,
        input_arg_name,
        input_arg_description,
        expected_version_param,
        result_type,
        expected_version_binding,
        update_scope_arguments,
        update_assurance,
        dependent_deletes,
        backend_marker,
        entity_name_lit,
        struct_name,
        mutations_struct,
        update_client_supplied,
        unsigned_checks,
        sql_dialect,
        pk_bind_value,
        update_policy_checks,
        update_assignments_graphql_call,
        updated_at_assignment,
        version_assignment,
        pk_id_for_current,
        sql_table_name,
        graphql_post_image_check,
        pk_id_for_entity,
        notify_on_updated,
        mutation_output_release,
        update_many_operation_description,
        update_many_mutation_name,
        principal_key_update_reset,
        update_many_requires_scopes,
        where_arg_name,
        where_arg_description,
        where_input,
        update_many_result_type,
        update_many_scope_arguments,
        notify_bulk_updated,
        generates_public_update,
        transient_argument,
        transient_default_check,
        transient_store,
        has_transient_input,
    } = input;
    let entity = write_entity(struct_name);
    let request = admitted_request();
    let admit_update = admit_request(struct_name, "Update", update_scope_arguments);
    let before_hook = Hook {
        request: &request,
        phase: "Before",
        action: quote! { ::graphql_orm::graphql::orm::ChangeAction::Updated },
        id: pk_id_for_current.clone(),
        changes: quote! { mutation_changes.clone() },
        before_state: quote! { ::std::option::Option::Some(before_state.clone()) },
        after_state: quote! { ::std::option::Option::None },
    }
    .dispatch();
    let after_hook = Hook {
        request: &request,
        phase: "After",
        action: quote! { ::graphql_orm::graphql::orm::ChangeAction::Updated },
        id: pk_id_for_entity.clone(),
        changes: quote! { mutation_changes.clone() },
        before_state: quote! { ::std::option::Option::Some(before_state) },
        after_state: quote! { after_state },
    }
    .dispatch();
    let transaction_start = Boundary::TransactionStart.emit(dependent_deletes);
    let transaction_end = Boundary::TransactionEnd.emit(dependent_deletes);
    let authority_boundary = Boundary::Authority.emit(dependent_deletes);
    let write_boundary = Boundary::BeforeWrite.emit(dependent_deletes);
    let after_transform = Boundary::AfterTransform.emit(dependent_deletes);
    let field_checks_start = Boundary::FieldChecksStart.emit(dependent_deletes);
    let field_checks_end = Boundary::FieldChecksEnd.emit(dependent_deletes);
    // #851: select and enforce the request's assurance level from the patch the
    // write applies and the locked row, inside the transaction and before the
    // `Before` hook and the UPDATE. A refusal returns before any commit, so
    // the transaction (and every related write in it) rolls back.
    let select_assurance = |current, input| match update_assurance {
        Some(selector) => {
            let select = &selector.select;
            let levels = &selector.levels;
            quote! {
                // Enforcement is checked first, so a schema without it is
                // refused before the selector reads the row.
                ::graphql_orm::graphql::assurance::enforce_selected_assurance(
                    ctx,
                    ::graphql_orm::graphql::orm::GraphqlOperationKind::Mutation,
                    #update_mutation_name,
                    &[#(#levels),*],
                    || -> ::graphql_orm::async_graphql::Result<&'static str> {
                        #select(
                            ::graphql_orm::graphql::assurance::UpdateAssuranceInput::<#struct_name, #update_input>::new(
                                #current,
                                #input,
                                #update_mutation_name,
                            ),
                        )
                    },
                )?;
            }
        }
        None => quote! {},
    };

    let selected_assurance = select_assurance(quote! { &current_entity }, quote! { &input });
    // Emit the selector in the mutation root's lexical scope, as in the
    // direct resolver. In particular, a host's Self::selector names that root.
    let (assurance_impl, assurance_call) = if update_assurance.is_some() {
        let enforce = select_assurance(quote! { current_entity }, quote! { input });
        (
            quote! {
                impl #mutations_struct {
                    fn __gom_enforce_update_assurance(
                        ctx: &::graphql_orm::async_graphql::Context<'_>,
                        current_entity: &#struct_name,
                        input: &#update_input,
                    ) -> ::graphql_orm::async_graphql::Result<()> {
                        #[allow(unused_imports)]
                        use ::graphql_orm::graphql::orm::{DatabaseEntity, EntityQuery, FromSqlRow, SqlValue};
                        #enforce
                        ::std::result::Result::Ok(())
                    }
                }
            },
            quote! { #mutations_struct::__gom_enforce_update_assurance(ctx, self, input) },
        )
    } else {
        (quote! {}, quote! { ::std::result::Result::Ok(()) })
    };

    // A GraphQL input object must declare at least one field, so the update
    // input and the roots that accept it exist only with a public member.
    let graphql_update_input_definition = if generates_public_update {
        let input_struct = crate::input_object::input_object(quote! {
            #[derive(Clone, Debug, Default)]
            #[graphql(name = #update_input_str, rename_fields = #field_case_rule)]
            struct #graphql_update_input {
                #(#graphql_update_input_fields)*
            }
        });
        quote! {
            #input_struct

            impl ::std::convert::From<#graphql_update_input> for #update_input {
                fn from(input: #graphql_update_input) -> Self {
                    Self {
                        #(#update_input_from_graphql_fields)*
                    }
                }
            }
        }
    } else {
        quote! {}
    };
    let body = if dependent_deletes {
        // The dependent-delete adapter still splits this body at its boundaries.
        quote! {
                ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)?;
                #transient_default_check
                use ::graphql_orm::graphql::orm::{DatabaseEntity, EntityQuery, FromSqlRow, SqlValue};
                let __gom_expected_version: ::std::option::Option<i64> = #expected_version_binding;

                #entity
                #admit_update
                let __gom_write = __gom_request.__admit_entity(ctx).await?;
                let __gom_authority = __gom_write.authority();
                let db = __gom_write.db();
                let pool = db.pool();
                let mut input: #update_input = input.into();
                #unsigned_checks
                #update_client_supplied
                #transaction_start
                let mut hook_ctx = __gom_write.begin(::graphql_orm::graphql::orm::TransactionMode::StateMachine).await?;
                #transient_store
                #transaction_end
                // Missing, filtered out, or neither readable nor writable:
                // indistinguishable to the client.
                let current_entity = __gom_write.__lock_target(
                    ctx,
                    &mut hook_ctx,
                    EntityQuery::<#struct_name, #backend_marker>::new()
                        .where_clause(
                            &::std::format!("{} = {}", #sql_dialect.render_identifier_path(#struct_name::PRIMARY_KEY), #struct_name::__gom_placeholder(1)),
                            #pk_bind_value
                        ),
                ).await?;
                let ::std::option::Option::Some(current_entity) = current_entity else {
                    return ::std::result::Result::Ok(#result_type::__gom_refusal(::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found"));
                };
                if __gom_expected_version.is_some()
                    && #struct_name::__gom_managed_version_of(&current_entity) != __gom_expected_version
                {
                    return ::std::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::new(
                        ::graphql_orm::graphql::errors::OrmErrorCode::Conflict,
                    ).into_graphql_error());
                }
                #authority_boundary
                {
                    let mut write_ctx = ::graphql_orm::graphql::orm::WriteInputContext::graphql_in_transaction(
                        ctx,
                        #entity_name_lit,
                        &mut hook_ctx,
                    );
                    db.run_before_update_with_context(
                        &mut write_ctx,
                        ::std::option::Option::Some(&current_entity as &(dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync)),
                        &mut input as &mut (dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync),
                    ).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
                }
                #principal_key_update_reset

                #after_transform

                // Build dynamic UPDATE SQL based on provided fields
                let mut set_clauses: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                let mut changed_fields: ::std::vec::Vec<&str> = ::std::vec::Vec::new();
                let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();

                #field_checks_start
                #(#update_policy_checks)*
                #field_checks_end
                #update_assignments_graphql_call

                // Update timestamp column when this entity defines one
                #updated_at_assignment
                #version_assignment

                if set_clauses.is_empty() {
                    return ::std::result::Result::Ok(#result_type::__gom_refusal(::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput, "No fields to update"));
                }
                // A row whose managed version cannot advance is refused before
                // the assurance selection (#851).
                #struct_name::__gom_require_managed_version_headroom(&current_entity)
                    .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                #selected_assurance
                let before_state = #struct_name::__gom_capture_entity_state(&current_entity)
                    .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                let mutation_changes = ::graphql_orm::graphql::orm::mutation_changes(&changed_fields, &values);
                #before_hook.await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;

                #write_boundary
                let sql = #struct_name::__gom_rebind_sql(&::std::format!(
                    "UPDATE {} SET {} WHERE {} = ?{}",
                    #sql_table_name,
                    set_clauses.join(", "),
                    #sql_dialect.render_identifier_path(#struct_name::PRIMARY_KEY),
                    ::std::format!(
                        "{}{}",
                        #struct_name::__gom_managed_version_guard(),
                        #struct_name::__gom_managed_version_expectation(__gom_expected_version),
                    ),
                ), 1);

                // Add the ID to the values for the WHERE clause
                values.push(#pk_bind_value);

                __gom_outcome.write_attempted();
                let result = hook_ctx.execute(&sql, &values).await;

                match result {
                    ::std::result::Result::Ok(r) if <#backend_marker as ::graphql_orm::graphql::orm::WriteBackend>::rows_affected(&r) == 1 => {
                        let entity = #struct_name::__gom_fetch_by_id_on(&mut hook_ctx, &id)
                            .await
                            .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;

                        match entity {
                            ::std::option::Option::Some(entity) => {
                                #graphql_post_image_check
                                let after_state = ::std::option::Option::Some(
                                    #struct_name::__gom_capture_entity_state(&entity)
                                        .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?
                                );

                                #after_hook.await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
                                #struct_name::__gom_queue_changed_event(
                                    &mut hook_ctx,
                                    ::graphql_orm::graphql::orm::ChangeAction::Updated,
                                    ::std::option::Option::Some(&entity),
                                ).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                                hook_ctx.commit_and_emit_tracked(::std::option::Option::Some(&__gom_outcome)).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;

                                // Invoke optional post-mutation hook.
                                #notify_on_updated

                                let mut result = #result_type::ok(entity);
                                #mutation_output_release
                                ::std::result::Result::Ok(result)
                            },
                            ::std::option::Option::None => ::std::result::Result::Ok(#result_type::__gom_refusal(::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found after update")),
                        }
                    }
                    ::std::result::Result::Ok(_) => ::std::result::Result::Err(::graphql_orm::async_graphql::Error::new("authorized update did not affect the exact locked row")),
                    ::std::result::Result::Err(e) => ::std::result::Result::Ok(#result_type::__gom_from_graphql_error(::graphql_orm::graphql::errors::graphql_error_from_sqlx(e))),
                }
        }
    } else {
        let (prefix, run_update) = if has_transient_input {
            (
                quote! {
                    ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)?;
                    #transient_default_check
                },
                quote! {
                    ::graphql_orm::graphql::orm::__run_generated_update_with_transient::<#struct_name, #backend_marker>(
                        ctx,
                        #update_scope_arguments,
                        || #pk_bind_value,
                        || ::std::convert::Into::into(input),
                        __gom_expected_version,
                        move |hook_ctx| {
                            #transient_store
                            ::std::result::Result::Ok(())
                        },
                        &__gom_outcome,
                    ).await?
                },
            )
        } else {
            (
                quote! {},
                quote! {
                    ::graphql_orm::graphql::orm::__run_generated_update::<#struct_name, #backend_marker>(
                        ctx,
                        #update_scope_arguments,
                        || #pk_bind_value,
                        || ::std::convert::Into::into(input),
                        __gom_expected_version,
                        &__gom_outcome,
                    ).await?
                },
            )
        };
        quote! {
            #prefix
            let __gom_expected_version: ::std::option::Option<i64> = #expected_version_binding;
            match #run_update {
                ::graphql_orm::graphql::orm::GeneratedUpdateOutcome::NotFound => ::std::result::Result::Ok(#result_type::__gom_refusal(
                    ::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found",
                )),
                ::graphql_orm::graphql::orm::GeneratedUpdateOutcome::NoFields => ::std::result::Result::Ok(#result_type::__gom_refusal(
                    ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput, "No fields to update",
                )),
                ::graphql_orm::graphql::orm::GeneratedUpdateOutcome::ReadbackMissing => ::std::result::Result::Ok(#result_type::__gom_refusal(
                    ::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found after update",
                )),
                ::graphql_orm::graphql::orm::GeneratedUpdateOutcome::WriteFailed(error) => {
                    ::std::result::Result::Ok(#result_type::__gom_from_graphql_error(error))
                }
                ::graphql_orm::graphql::orm::GeneratedUpdateOutcome::Updated { row: entity, db } => {
                    let pool = db.pool();
                    #notify_on_updated
                    let mut result = #result_type::ok(entity);
                    #mutation_output_release
                    ::std::result::Result::Ok(result)
                }
            }
        }
    };
    let update_adapter = if generates_public_update && !dependent_deletes {
        quote! {
            #assurance_impl
            impl ::graphql_orm::graphql::orm::GeneratedUpdate for #struct_name {
                type Input = #update_input;
                const __GOM_UPDATE_TABLE: &'static str = #sql_table_name;

                #[allow(unused_variables)]
                fn __gom_validate_update(input: &Self::Input) -> ::graphql_orm::async_graphql::Result<::std::collections::HashSet<&'static str>> {
                    #unsigned_checks
                    #update_client_supplied
                    ::std::result::Result::Ok(__gom_client_supplied)
                }

                #[allow(unused_mut, unused_variables, unused_imports)]
                async fn __gom_prepare_update<'a>(
                    ctx: &'a ::graphql_orm::async_graphql::Context<'_>,
                    db: &'a ::graphql_orm::db::Database<#backend_marker>,
                    __gom_current_entity: &'a Self,
                    mut input: Self::Input,
                    __gom_client_supplied: ::std::collections::HashSet<&'static str>,
                ) -> ::graphql_orm::async_graphql::Result<(Self::Input, ::graphql_orm::graphql::orm::GeneratedUpdateAssignments)> {
                    use ::graphql_orm::graphql::orm::{DatabaseEntity, SqlValue};
                    #principal_key_update_reset
                    ::graphql_orm::graphql::orm::__apply_generated_update_fields::<#backend_marker, #update_input>(
                        db,
                        ctx,
                        #entity_name_lit,
                        __gom_current_entity as &(dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync),
                        &mut input,
                        &__gom_client_supplied,
                        #struct_name::__GOM_UPDATE_FIELDS,
                    ).await?;
                    let mut set_clauses = ::std::vec::Vec::new();
                    let mut changed_fields = ::std::vec::Vec::new();
                    let mut values = ::std::vec::Vec::new();
                    #update_assignments_graphql_call
                    #updated_at_assignment
                    #version_assignment
                    ::std::result::Result::Ok((input, ::graphql_orm::graphql::orm::GeneratedUpdateAssignments {
                        set_clauses,
                        changed_fields,
                        values,
                    }))
                }

                fn __gom_update_version(&self) -> ::std::option::Option<i64> {
                    Self::__gom_managed_version_of(self)
                }

                fn __gom_require_update_version_headroom(&self) -> ::graphql_orm::Result<()> {
                    Self::__gom_require_managed_version_headroom(self)
                }

                fn __gom_update_version_predicate(expected: ::std::option::Option<i64>) -> ::std::string::String {
                    let mut predicate = ::std::string::String::from(Self::__gom_managed_version_guard());
                    predicate.push_str(&Self::__gom_managed_version_expectation(expected));
                    predicate
                }

                #[allow(unused_variables)]
                fn __gom_select_update_assurance(
                    &self,
                    ctx: &::graphql_orm::async_graphql::Context<'_>,
                    input: &Self::Input,
                ) -> ::graphql_orm::async_graphql::Result<()> {
                    #assurance_call
                }

                async fn __gom_read_updated_row(
                    hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    key: ::graphql_orm::graphql::orm::SqlValue,
                ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                    Self::__gom_fetch_by_bound_id(
                        hook_ctx,
                        key,
                        ::graphql_orm::__private::repository_write::RowLockMode::ForUpdate,
                    )
                    .await
                }

                async fn __gom_queue_update_event<'a>(
                    &'a self,
                    hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                ) -> ::graphql_orm::Result<()> {
                    Self::__gom_queue_changed_event(
                        hook_ctx,
                        ::graphql_orm::graphql::orm::ChangeAction::Updated,
                        ::std::option::Option::Some(self),
                    ).await
                }
            }
        }
    } else {
        quote! {}
    };
    let update_graphql_method = if generates_public_update {
        quote! {
            #[doc = #update_operation_description]
            #[graphql(name = #update_mutation_name, #update_requires_scopes #authenticated_directive)]
            async fn update(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                #[graphql(name = #id_arg_name, desc = #id_arg_description)] id: #pk_type,
                #[graphql(name = #input_arg_name, desc = #input_arg_description)] input: #graphql_update_input,
                #expected_version_param
                #transient_argument
            ) -> ::graphql_orm::async_graphql::Result<#result_type> {
                // The root's error reports what its write did (opt-in).
                let __gom_outcome = ::graphql_orm::graphql::errors::MutationOutcomeTracker::new();
                let __gom_result: ::graphql_orm::async_graphql::Result<#result_type> = async {
                    #body
            }.await;
                __gom_outcome.finish::<_, #backend_marker>(ctx, __gom_result)
            }
        }
    } else {
        quote! {}
    };
    let update_many_graphql_method = if generates_public_update {
        quote! {
            #[doc = #update_many_operation_description]
            #[graphql(name = #update_many_mutation_name, #update_many_requires_scopes #authenticated_directive)]
            async fn update_many(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                #[__gom_catalogue_type(Option<#where_input>)]
                #[graphql(name = #where_arg_name, desc = #where_arg_description)] where_input: ::std::option::Option<#where_input>,
                #[graphql(name = #input_arg_name, desc = #input_arg_description)] input: #graphql_update_input,
            ) -> ::graphql_orm::async_graphql::Result<#update_many_result_type> {
                // The root's error reports what its write did (opt-in).
                let __gom_outcome = ::graphql_orm::graphql::errors::MutationOutcomeTracker::new();
                let __gom_result: ::graphql_orm::async_graphql::Result<#update_many_result_type> = async {
                    match ::graphql_orm::graphql::orm::__run_generated_bulk_update::<#struct_name, #backend_marker>(
                        ctx,
                        #update_many_scope_arguments,
                        where_input,
                        input.into(),
                        &__gom_outcome,
                    ).await? {
                        ::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::EmptyFilter(message) => {
                            ::std::result::Result::Ok(#update_many_result_type::__gom_refusal(
                                ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput,
                                message,
                            ))
                        }
                        ::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::Refused(error) => {
                            ::std::result::Result::Ok(#update_many_result_type::from_graphql_error(error))
                        }
                        ::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::Committed {
                            count: affected_count,
                            rows: notification_rows,
                            db,
                        } => {
                            let _ = (&notification_rows, db);
                            #[allow(unused_mut)]
                            let mut result = #update_many_result_type::ok(affected_count);
                            #notify_bulk_updated
                            ::std::result::Result::Ok(result)
                        }
                    }
                }.await;
                __gom_outcome.finish::<_, #backend_marker>(ctx, __gom_result)
            }
        }
    } else {
        quote! {}
    };
    (
        graphql_update_input_definition,
        update_graphql_method,
        update_many_graphql_method,
        update_adapter,
    )
}
