use crate::entity::UpdateAssuranceMetadata;

use proc_macro2::TokenStream;
use quote::quote;

/// The complete-key argument and the composite repository parts of a
/// composite-key update or delete (#1617).
pub(in crate::operations) struct CompositeKeyArgument<'a> {
    pub(in crate::operations) key_type: &'a syn::Ident,
    pub(in crate::operations) key_arg_name: &'a str,
    pub(in crate::operations) key_arg_description: &'a str,
    /// Captures the client-supplied update fields of `input`.
    pub(in crate::operations) update_client_supplied: &'a TokenStream,
    /// Requotes the pushed `SET` clauses as the composite repository does.
    pub(in crate::operations) requote_set_clauses: &'a TokenStream,
}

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
    pub(in crate::operations) backend_marker: &'a TokenStream,
    pub(in crate::operations) struct_name: &'a syn::Ident,
    pub(in crate::operations) mutations_struct: &'a syn::Ident,
    pub(in crate::operations) input_checks: &'a TokenStream,
    pub(in crate::operations) pk_bind_value: &'a TokenStream,
    pub(in crate::operations) update_assignments_shared_with_graphql: bool,
    pub(in crate::operations) update_assignments_graphql_call: &'a TokenStream,
    pub(in crate::operations) updated_at_assignment: &'a TokenStream,
    pub(in crate::operations) version_assignment: &'a TokenStream,
    pub(in crate::operations) has_managed_version: bool,
    pub(in crate::operations) sql_table_name: &'a str,
    pub(in crate::operations) notify_on_updated: &'a TokenStream,
    pub(in crate::operations) mutation_output_release: &'a TokenStream,
    pub(in crate::operations) update_many_operation_description: &'a str,
    pub(in crate::operations) update_many_mutation_name: &'a str,
    pub(in crate::operations) update_many_requires_scopes: &'a TokenStream,
    pub(in crate::operations) where_arg_name: &'a str,
    pub(in crate::operations) where_arg_description: &'a str,
    pub(in crate::operations) where_input: &'a syn::Ident,
    pub(in crate::operations) update_many_result_type: &'a syn::Ident,
    pub(in crate::operations) update_many_scope_arguments: &'a TokenStream,
    pub(in crate::operations) notify_bulk_updated: &'a TokenStream,
    pub(in crate::operations) generates_public_update: bool,
    pub(in crate::operations) transient_arg_name: Option<&'a str>,
    pub(in crate::operations) transient_argument: &'a TokenStream,
    pub(in crate::operations) transient_store: &'a TokenStream,
    pub(in crate::operations) has_transient_input: bool,
    pub(in crate::operations) composite: Option<CompositeKeyArgument<'a>>,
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
        backend_marker,
        struct_name,
        mutations_struct,
        input_checks,
        pk_bind_value,
        update_assignments_shared_with_graphql,
        update_assignments_graphql_call,
        updated_at_assignment,
        version_assignment,
        has_managed_version,
        sql_table_name,
        notify_on_updated,
        mutation_output_release,
        update_many_operation_description,
        update_many_mutation_name,
        update_many_requires_scopes,
        where_arg_name,
        where_arg_description,
        where_input,
        update_many_result_type,
        update_many_scope_arguments,
        notify_bulk_updated,
        generates_public_update,
        transient_arg_name,
        transient_argument,
        transient_store,
        has_transient_input,
        composite,
    } = input;

    // #851: select and enforce the request's assurance level from the patch the
    // write applies and the locked row, inside the transaction and before the
    // `Before` hook and the UPDATE. A refusal returns before any commit, so
    // the transaction (and every related write in it) rolls back.
    // Emit the selector in the mutation root's lexical scope, as in the
    // direct resolver. In particular, a host's Self::selector names that root.
    let (assurance_impl, assurance_method) = match update_assurance {
        Some(selector) => {
            let select = &selector.select;
            let levels = &selector.levels;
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
                                            current_entity,
                                            input,
                                            #update_mutation_name,
                                        ),
                                    )
                                },
                            )?;
                            ::std::result::Result::Ok(())
                        }
                    }
                },
                quote! {
                    fn __gom_select_update_assurance(
                        &self,
                        ctx: &::graphql_orm::async_graphql::Context<'_>,
                        input: &Self::Input,
                    ) -> ::graphql_orm::async_graphql::Result<()> {
                        #mutations_struct::__gom_enforce_update_assurance(ctx, self, input)
                    }
                },
            )
        }
        None => (quote! {}, quote! {}),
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

    // A composite-key update binds the complete key, not a single `id`.
    let (run_update_fn, run_update_with_transient_fn, key_binding) = match &composite {
        Some(_) => (
            quote! { __run_generated_composite_update },
            quote! { __run_generated_composite_update_with_transient },
            quote! { key },
        ),
        None => (
            quote! { __run_generated_update },
            quote! { __run_generated_update_with_transient },
            quote! { || #pk_bind_value },
        ),
    };
    let (prefix, run_update) = if has_transient_input {
        let transient_default_check = transient_arg_name.map(|name| {
            quote! {
                if let ::std::result::Result::Err(__gom_err) =
                    ::graphql_orm::graphql::orm::__refuse_transient_variable_defaults(ctx, #name)
                {
                    return __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(ctx, ::std::result::Result::Err(__gom_err));
                }
            }
        });
        (
            quote! {
                if let ::std::result::Result::Err(__gom_err) =
                    ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)
                {
                    return __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(ctx, ::std::result::Result::Err(__gom_err));
                }
                #transient_default_check
            },
            quote! {
                ::graphql_orm::graphql::orm::#run_update_with_transient_fn::<#struct_name, #backend_marker>(
                    ctx,
                    #update_scope_arguments,
                    #key_binding,
                    || ::std::convert::Into::into(input),
                    __gom_expected_version,
                    move |hook_ctx| {
                        #transient_store
                        ::std::result::Result::Ok(())
                    },
                    &__gom_outcome,
                ).await
            },
        )
    } else {
        (
            quote! {},
            quote! {
                ::graphql_orm::graphql::orm::#run_update_fn::<#struct_name, #backend_marker>(
                    ctx,
                    #update_scope_arguments,
                    #key_binding,
                    || ::std::convert::Into::into(input),
                    __gom_expected_version,
                    &__gom_outcome,
                ).await
            },
        )
    };
    let body = quote! {
        #prefix
        let __gom_expected_version: ::std::option::Option<i64> = #expected_version_binding;
        match #run_update {
            ::std::result::Result::Err(__gom_err) => {
                __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(ctx, ::std::result::Result::Err(__gom_err))
            }
            ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedUpdateOutcome::NotFound) => ::std::result::Result::Ok(#result_type::__gom_refusal(
                ::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found",
            )),
            ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedUpdateOutcome::NoFields) => ::std::result::Result::Ok(#result_type::__gom_refusal(
                ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput, "No fields to update",
            )),
            ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedUpdateOutcome::ReadbackMissing) => ::std::result::Result::Ok(#result_type::__gom_refusal(
                ::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found after update",
            )),
            ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedUpdateOutcome::WriteFailed(error)) => {
                ::std::result::Result::Ok(#result_type::__gom_from_graphql_error(error))
            }
            ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedUpdateOutcome::Updated { row: entity, db }) => {
                let pool = db.pool();
                #notify_on_updated
                let mut result = #result_type::ok(entity);
                #mutation_output_release
                ::std::result::Result::Ok(result)
            }
        }
    };

    let validate_update_method = if input_checks.is_empty() {
        quote! {}
    } else {
        quote! {
            fn __gom_validate_update(input: &Self::Input) -> ::graphql_orm::async_graphql::Result<::std::collections::HashSet<&'static str>> {
                #input_checks
                ::std::result::Result::Ok(<Self as ::graphql_orm::__private::repository_write::GeneratedSingleKeyRepository>::__gom_client_supplied_update_fields(input))
            }
        }
    };
    let build_assignments_method = if update_assignments_shared_with_graphql {
        quote! {}
    } else {
        quote! {
            #[allow(unused_mut, unused_variables, unused_imports)]
            fn __gom_build_graphql_update_assignments(
                input: &Self::Input,
            ) -> ::graphql_orm::async_graphql::Result<::graphql_orm::graphql::orm::GeneratedUpdateAssignments> {
                use ::graphql_orm::graphql::orm::{DatabaseEntity, SqlValue};
                let mut set_clauses = ::std::vec::Vec::new();
                let mut changed_fields = ::std::vec::Vec::new();
                let mut values = ::std::vec::Vec::new();
                #update_assignments_graphql_call
                #updated_at_assignment
                #version_assignment
                ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedUpdateAssignments {
                    set_clauses,
                    changed_fields,
                    values,
                })
            }
        }
    };
    let version_methods = if has_managed_version {
        quote! {
            fn __gom_update_version(&self) -> ::std::option::Option<i64> {
                Self::__gom_managed_version_of(self)
            }

            fn __gom_update_version_predicate(expected: ::std::option::Option<i64>) -> ::std::string::String {
                let mut predicate = ::std::string::String::from(Self::__gom_managed_version_guard());
                predicate.push_str(&Self::__gom_managed_version_expectation(expected));
                predicate
            }
        }
    } else {
        quote! {}
    };
    let update_adapter = if let (true, Some(composite)) = (generates_public_update, &composite) {
        let CompositeKeyArgument {
            update_client_supplied,
            requote_set_clauses,
            ..
        } = composite;
        let composite_version_methods = if has_managed_version {
            quote! {
                fn __gom_update_version(&self) -> ::std::option::Option<i64> {
                    Self::__gom_managed_version_of(self)
                }

                fn __gom_update_version_expectation(expected: ::std::option::Option<i64>) -> ::std::string::String {
                    Self::__gom_managed_version_expectation(expected)
                }
            }
        } else {
            quote! {}
        };
        quote! {
            #assurance_impl
            impl ::graphql_orm::graphql::orm::GeneratedCompositeUpdate for #struct_name {
                type Input = #update_input;

                fn __gom_key_predicate() -> &'static str {
                    Self::__gom_key_where_clause()
                }

                #[allow(unused_variables)]
                fn __gom_validate_update(input: &Self::Input) -> ::graphql_orm::async_graphql::Result<::std::collections::HashSet<&'static str>> {
                    #input_checks
                    #update_client_supplied
                    ::std::result::Result::Ok(__gom_client_supplied)
                }

                #[allow(unused_mut, unused_variables, unused_imports)]
                fn __gom_build_graphql_update_assignments(
                    input: &Self::Input,
                ) -> ::graphql_orm::async_graphql::Result<::graphql_orm::graphql::orm::GeneratedUpdateAssignments> {
                    use ::graphql_orm::graphql::orm::{DatabaseEntity, SqlValue};
                    let mut set_clauses: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                    let mut changed_fields: ::std::vec::Vec<&'static str> = ::std::vec::Vec::new();
                    let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                    #update_assignments_graphql_call
                    #requote_set_clauses
                    #updated_at_assignment
                    #version_assignment
                    ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedUpdateAssignments {
                        set_clauses,
                        changed_fields,
                        values,
                    })
                }

                #composite_version_methods
                #assurance_method
            }
        }
    } else if generates_public_update {
        quote! {
            #assurance_impl
            impl ::graphql_orm::graphql::orm::GeneratedUpdate for #struct_name {
                type Input = #update_input;
                const __GOM_UPDATE_TABLE: &'static str = #sql_table_name;

                #validate_update_method
                #build_assignments_method
                #version_methods
                #assurance_method
            }
        }
    } else {
        quote! {}
    };
    let key_parameter = match &composite {
        Some(CompositeKeyArgument {
            key_type,
            key_arg_name,
            key_arg_description,
            ..
        }) => quote! {
            #[graphql(name = #key_arg_name, desc = #key_arg_description)] key: #key_type,
        },
        None => quote! {
            #[graphql(name = #id_arg_name, desc = #id_arg_description)] id: #pk_type,
        },
    };
    let update_graphql_method = if generates_public_update {
        quote! {
            #[doc = #update_operation_description]
            #[graphql(name = #update_mutation_name, #update_requires_scopes #authenticated_directive)]
            async fn update(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                #key_parameter
                #[graphql(name = #input_arg_name, desc = #input_arg_description)] input: #graphql_update_input,
                #expected_version_param
                #transient_argument
            ) -> ::graphql_orm::async_graphql::Result<#result_type> {
                // The root's error reports what its write did (opt-in).
                let __gom_outcome = ::graphql_orm::graphql::errors::MutationOutcomeTracker::new();
                #body
            }
        }
    } else {
        quote! {}
    };
    // Composite-key entities generate no bulk update (#1617).
    let update_many_graphql_method = if generates_public_update && composite.is_none() {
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
                match ::graphql_orm::graphql::orm::__run_generated_bulk_update::<#struct_name, #backend_marker>(
                    ctx,
                    #update_many_scope_arguments,
                    where_input,
                    input.into(),
                    &__gom_outcome,
                ).await {
                    ::std::result::Result::Err(__gom_err) => {
                        __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(ctx, ::std::result::Result::Err(__gom_err))
                    }
                    ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::EmptyFilter(message)) => {
                        ::std::result::Result::Ok(#update_many_result_type::__gom_refusal(
                            ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput,
                            message,
                        ))
                    }
                    ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::Refused(error)) => {
                        ::std::result::Result::Ok(#update_many_result_type::from_graphql_error(error))
                    }
                    ::std::result::Result::Ok(::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::Committed {
                        count: affected_count,
                        rows: notification_rows,
                        db,
                    }) => {
                        let _ = (&notification_rows, db);
                        #[allow(unused_mut)]
                        let mut result = #update_many_result_type::ok(affected_count);
                        #notify_bulk_updated
                        ::std::result::Result::Ok(result)
                    }
                }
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
