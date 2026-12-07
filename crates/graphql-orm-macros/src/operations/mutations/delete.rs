use proc_macro2::TokenStream;
use quote::quote;

pub(in crate::operations) struct SingleInput<'a> {
    pub(in crate::operations) delete_operation_description: &'a str,
    pub(in crate::operations) delete_mutation_name: &'a str,
    pub(in crate::operations) delete_requires_scopes: &'a TokenStream,
    pub(in crate::operations) authenticated_directive: &'a TokenStream,
    pub(in crate::operations) id_arg_name: &'a str,
    pub(in crate::operations) id_arg_description: &'a str,
    pub(in crate::operations) pk_type: &'a TokenStream,
    pub(in crate::operations) expected_version_param: &'a TokenStream,
    pub(in crate::operations) result_type: &'a syn::Ident,
    pub(in crate::operations) expected_version_binding: &'a TokenStream,
    pub(in crate::operations) delete_scope_arguments: &'a TokenStream,
    pub(in crate::operations) dependent_deletes: bool,
    pub(in crate::operations) backend_marker: &'a TokenStream,
    pub(in crate::operations) struct_name: &'a syn::Ident,
    pub(in crate::operations) pk_bind_value: &'a TokenStream,
    pub(in crate::operations) sql_table_name: &'a str,
    pub(in crate::operations) notify_on_deleted: &'a TokenStream,
    pub(in crate::operations) transient_argument: &'a TokenStream,
    pub(in crate::operations) transient_default_check: &'a TokenStream,
    pub(in crate::operations) transient_store: &'a TokenStream,
    pub(in crate::operations) has_transient_input: bool,
}

pub(in crate::operations) fn single(input: SingleInput<'_>) -> (TokenStream, TokenStream) {
    let SingleInput {
        delete_operation_description,
        delete_mutation_name,
        delete_requires_scopes,
        authenticated_directive,
        id_arg_name,
        id_arg_description,
        pk_type,
        expected_version_param,
        result_type,
        expected_version_binding,
        delete_scope_arguments,
        dependent_deletes,
        backend_marker,
        struct_name,
        pk_bind_value,
        sql_table_name,
        notify_on_deleted,
        transient_argument,
        transient_default_check,
        transient_store,
        has_transient_input,
    } = input;
    let body = if dependent_deletes {
        let run_delete = if has_transient_input {
            quote! {
                ::graphql_orm::__private::write_pipeline::__run_generated_dependent_delete_with_transient::<#struct_name, #backend_marker>(
                    ctx,
                    #delete_scope_arguments,
                    || #pk_bind_value,
                    __gom_expected_version,
                    move |hook_ctx| {
                        #transient_store
                        ::std::result::Result::Ok(())
                    },
                    &__gom_outcome,
                ).await?
            }
        } else {
            quote! {
                ::graphql_orm::__private::write_pipeline::__run_generated_dependent_delete::<#struct_name, #backend_marker>(
                    ctx,
                    #delete_scope_arguments,
                    || #pk_bind_value,
                    __gom_expected_version,
                    &__gom_outcome,
                ).await?
            }
        };
        quote! {
            match #run_delete {
                ::graphql_orm::__private::write_pipeline::GeneratedDependentDeleteOutcome::NotFound => ::std::result::Result::Ok(#result_type::__gom_refusal(
                    ::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found",
                )),
                ::graphql_orm::__private::write_pipeline::GeneratedDependentDeleteOutcome::Rejected(rejection) => {
                    ::std::result::Result::Ok(#result_type::__gom_rejected(rejection.message, rejection.code))
                }
                ::graphql_orm::__private::write_pipeline::GeneratedDependentDeleteOutcome::Deleted => {
                    ::std::result::Result::Ok(#result_type::__gom_deleted())
                }
            }
        }
    } else {
        let run_delete = if has_transient_input {
            quote! {
                ::graphql_orm::graphql::orm::__run_generated_delete_with_transient::<#struct_name, #backend_marker>(
                    ctx,
                    #delete_scope_arguments,
                    || #pk_bind_value,
                    __gom_expected_version,
                    move |hook_ctx| {
                        #transient_store
                        ::std::result::Result::Ok(())
                    },
                    &__gom_outcome,
                ).await?
            }
        } else {
            quote! {
                ::graphql_orm::graphql::orm::__run_generated_delete::<#struct_name, #backend_marker>(
                    ctx,
                    #delete_scope_arguments,
                    || #pk_bind_value,
                    __gom_expected_version,
                    &__gom_outcome,
                ).await?
            }
        };
        quote! {
            match #run_delete {
                ::graphql_orm::graphql::orm::GeneratedDeleteOutcome::NotFound => ::std::result::Result::Ok(#result_type::__gom_refusal(
                    ::graphql_orm::graphql::errors::OrmErrorCode::NotFound, "Entity not found",
                )),
                ::graphql_orm::graphql::orm::GeneratedDeleteOutcome::WriteFailed(error) => {
                    ::std::result::Result::Ok(#result_type::__gom_from_graphql_error(error))
                }
                ::graphql_orm::graphql::orm::GeneratedDeleteOutcome::Deleted { row: entity, db } => {
                    let pool = db.pool();
                    #notify_on_deleted
                    ::std::result::Result::Ok(#result_type::__gom_deleted())
                }
            }
        }
    };
    let adapter = quote! {
        impl ::graphql_orm::graphql::orm::GeneratedDelete for #struct_name {
            const __GOM_DELETE_TABLE: &'static str = #sql_table_name;

            fn __gom_delete_version(&self) -> ::std::option::Option<i64> {
                Self::__gom_managed_version_of(self)
            }

            fn __gom_delete_version_predicate(expected: ::std::option::Option<i64>) -> ::std::string::String {
                Self::__gom_managed_version_expectation(expected)
            }

            async fn __gom_queue_delete_event<'a>(
                &'a self,
                tx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
            ) -> ::graphql_orm::Result<()> {
                Self::__gom_queue_changed_event(
                    tx,
                    ::graphql_orm::graphql::orm::ChangeAction::Deleted,
                    ::std::option::Option::Some(self),
                ).await
            }
        }
    };
    let transient_validation_check = if has_transient_input {
        quote! {
            ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)?;
        }
    } else {
        TokenStream::new()
    };
    let method = quote! {
        #[doc = #delete_operation_description]
        #[graphql(name = #delete_mutation_name, #delete_requires_scopes #authenticated_directive)]
        async fn delete(
            &self,
            ctx: &::graphql_orm::async_graphql::Context<'_>,
            #[graphql(name = #id_arg_name, desc = #id_arg_description)] id: #pk_type,
            #expected_version_param
            #transient_argument
        ) -> ::graphql_orm::async_graphql::Result<#result_type> {
            let __gom_outcome = ::graphql_orm::graphql::errors::MutationOutcomeTracker::new();
            let __gom_result: ::graphql_orm::async_graphql::Result<#result_type> = async {
                #transient_validation_check
                #transient_default_check
                let __gom_expected_version: ::std::option::Option<i64> = #expected_version_binding;
                #body
            }.await;
            __gom_outcome.finish::<_, #backend_marker>(ctx, __gom_result)
        }
    };
    (method, adapter)
}

pub(in crate::operations) struct BulkInput<'a> {
    pub(in crate::operations) delete_many_operation_description: &'a str,
    pub(in crate::operations) delete_many_mutation_name: &'a str,
    pub(in crate::operations) delete_many_requires_scopes: &'a TokenStream,
    pub(in crate::operations) authenticated_directive: &'a TokenStream,
    pub(in crate::operations) where_arg_name: &'a str,
    pub(in crate::operations) where_arg_description: &'a str,
    pub(in crate::operations) where_input: &'a syn::Ident,
    pub(in crate::operations) delete_many_result_type: &'a syn::Ident,
    pub(in crate::operations) reject_unplanned_delete_effects: &'a TokenStream,
    pub(in crate::operations) delete_many_scope_arguments: &'a TokenStream,
    pub(in crate::operations) backend_marker: &'a TokenStream,
    pub(in crate::operations) struct_name: &'a syn::Ident,
    pub(in crate::operations) notify_bulk_deleted: &'a TokenStream,
}

pub(in crate::operations) fn bulk(input: BulkInput<'_>) -> TokenStream {
    let BulkInput {
        delete_many_operation_description,
        delete_many_mutation_name,
        delete_many_requires_scopes,
        authenticated_directive,
        where_arg_name,
        where_arg_description,
        where_input,
        delete_many_result_type,
        reject_unplanned_delete_effects,
        delete_many_scope_arguments,
        backend_marker,
        struct_name,
        notify_bulk_deleted,
    } = input;
    let reject_unplanned = !reject_unplanned_delete_effects.is_empty();
    quote! {
            #[doc = #delete_many_operation_description]
            #[graphql(name = #delete_many_mutation_name, #delete_many_requires_scopes #authenticated_directive)]
            async fn delete_many(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                #[__gom_catalogue_type(Option<#where_input>)]
                #[graphql(name = #where_arg_name, desc = #where_arg_description)] where_input: ::std::option::Option<#where_input>,
            ) -> ::graphql_orm::async_graphql::Result<#delete_many_result_type> {
                // The root's error reports what its write did (opt-in).
                let __gom_outcome = ::graphql_orm::graphql::errors::MutationOutcomeTracker::new();
                let __gom_result: ::graphql_orm::async_graphql::Result<#delete_many_result_type> = async {
                    match ::graphql_orm::graphql::orm::__run_generated_bulk_delete::<#struct_name, #backend_marker>(
                        ctx,
                        #delete_many_scope_arguments,
                        where_input,
                        #reject_unplanned,
                        &__gom_outcome,
                    ).await? {
                        ::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::EmptyFilter(message) => {
                            ::std::result::Result::Ok(#delete_many_result_type::__gom_refusal(
                                ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput,
                                message,
                            ))
                        }
                        ::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::Refused(error) => {
                            ::std::result::Result::Ok(#delete_many_result_type::from_graphql_error(error))
                        }
                        ::graphql_orm::graphql::orm::GeneratedBulkWriteOutcome::Committed {
                            count: deleted_count,
                            rows: notification_rows,
                            db,
                        } => {
                            let _ = (&notification_rows, db);
                            #[allow(unused_mut)]
                            let mut result = #delete_many_result_type::ok(deleted_count);
                            #notify_bulk_deleted
                            ::std::result::Result::Ok(result)
                        }
                    }
                }.await;
                __gom_outcome.finish::<_, #backend_marker>(ctx, __gom_result)
            }
    }
}
