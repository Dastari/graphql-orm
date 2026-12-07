use crate::operations::nested_create::{Child, ChildPipeline, Parent};
use proc_macro2::TokenStream;
use quote::quote;

pub(in crate::operations) struct CreateInput<'a> {
    pub(in crate::operations) create_input_str: &'a str,
    pub(in crate::operations) field_case_rule: &'a str,
    pub(in crate::operations) graphql_create_input: &'a syn::Ident,
    pub(in crate::operations) graphql_create_input_fields: &'a [TokenStream],
    pub(in crate::operations) create_input: &'a syn::Ident,
    pub(in crate::operations) create_input_from_graphql_fields: &'a [TokenStream],
    pub(in crate::operations) create_operation_description: &'a str,
    pub(in crate::operations) create_mutation_name: &'a str,
    pub(in crate::operations) create_requires_scopes: &'a TokenStream,
    pub(in crate::operations) authenticated_directive: &'a TokenStream,
    pub(in crate::operations) input_arg_name: &'a str,
    pub(in crate::operations) input_arg_description: &'a str,
    pub(in crate::operations) result_type: &'a syn::Ident,
    pub(in crate::operations) create_scope_arguments: &'a TokenStream,
    pub(in crate::operations) create_key_type: &'a syn::Ident,
    pub(in crate::operations) backend_marker: &'a TokenStream,
    pub(in crate::operations) struct_name: &'a syn::Ident,
    pub(in crate::operations) create_client_supplied: &'a TokenStream,
    pub(in crate::operations) created_key_init: &'a TokenStream,
    pub(in crate::operations) insert_sql: &'a str,
    pub(in crate::operations) pre_transform_checks: &'a TokenStream,
    pub(in crate::operations) post_transform_checks: &'a TokenStream,
    pub(in crate::operations) create_policy_checks: &'a TokenStream,
    pub(in crate::operations) prepend_pk_bind: &'a TokenStream,
    pub(in crate::operations) insert_binds_graphql: &'a [TokenStream],
    pub(in crate::operations) create_mutation_field_literals: &'a [syn::LitStr],
    pub(in crate::operations) create_hook_input_key_id: &'a TokenStream,
    pub(in crate::operations) create_hook_row_key_id: &'a TokenStream,
    pub(in crate::operations) create_graphql_event_entity: &'a TokenStream,
    pub(in crate::operations) create_output_binding: &'a TokenStream,
    pub(in crate::operations) create_output_authorization: &'a TokenStream,
    pub(in crate::operations) result_error_code_none: &'a TokenStream,
    pub(in crate::operations) notify_on_created: &'a TokenStream,
    pub(in crate::operations) generates_public_create: bool,
    pub(in crate::operations) nested_parent: Option<&'a Parent>,
    pub(in crate::operations) nested_child: Option<Child<'a>>,
    pub(in crate::operations) transient_arg_name: Option<&'a str>,
    pub(in crate::operations) transient_argument: &'a TokenStream,
    pub(in crate::operations) transient_default_check: &'a TokenStream,
    pub(in crate::operations) transient_store: &'a TokenStream,
    pub(in crate::operations) has_transient_input: bool,
}

pub(in crate::operations) fn create(
    input: CreateInput<'_>,
) -> (TokenStream, TokenStream, TokenStream) {
    let CreateInput {
        create_input_str,
        field_case_rule,
        graphql_create_input,
        graphql_create_input_fields,
        create_input,
        create_input_from_graphql_fields,
        create_operation_description,
        create_mutation_name,
        create_requires_scopes,
        authenticated_directive,
        input_arg_name,
        input_arg_description,
        result_type,
        create_scope_arguments,
        create_key_type,
        backend_marker,
        struct_name,
        create_client_supplied,
        created_key_init,
        insert_sql,
        pre_transform_checks,
        post_transform_checks,
        create_policy_checks,
        prepend_pk_bind,
        insert_binds_graphql,
        create_mutation_field_literals,
        create_hook_input_key_id,
        create_hook_row_key_id,
        create_graphql_event_entity,
        create_output_binding,
        create_output_authorization,
        result_error_code_none,
        notify_on_created,
        generates_public_create,
        nested_parent,
        nested_child,
        transient_arg_name,
        transient_argument,
        transient_default_check,
        transient_store,
        has_transient_input,
    } = input;
    let nested_fields = nested_parent.map(Parent::fields);
    let nested_assertions = nested_parent.map(Parent::assertions);
    let nested_child_only = (nested_child.is_some() && nested_parent.is_none()).then(|| {
        quote! {
            let __gom_nested = false;
        }
    });
    // Only a create input with a public member is a valid GraphQL input. Upsert
    // shares it and is generated only where create is.
    let graphql_create_input_definition = if generates_public_create {
        let input_struct = crate::input_object::input_object(quote! {
            #[derive(Clone, Debug)]
            #[graphql(name = #create_input_str, rename_fields = #field_case_rule)]
            struct #graphql_create_input {
                #(#graphql_create_input_fields)*
                #nested_fields
            }
        });
        quote! {
            #nested_assertions
            #input_struct

            impl ::std::convert::From<#graphql_create_input> for #create_input {
                fn from(input: #graphql_create_input) -> Self {
                    Self {
                        #(#create_input_from_graphql_fields)*
                    }
                }
            }
        }
    } else {
        quote! {}
    };
    let prepare_insert = quote! {
        #post_transform_checks
        #created_key_init
        let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
        #create_policy_checks
        #prepend_pk_bind
        #(#insert_binds_graphql)*
    };
    let nested_child_definition = nested_child.map_or_else(TokenStream::new, |child| {
        child.generate(ChildPipeline {
            struct_name,
            field_case_rule,
            backend_marker,
            create_mutation_name,
            input_arg_name,
            create_input,
            pre_transform_checks,
            create_client_supplied,
            create_hook_input_key_id,
            create_hook_row_key_id,
        })
    });

    let body = if let Some(parent) = nested_parent {
        let adapter_name = quote::format_ident!("__Gom{}NestedCreateAdapter", struct_name);
        let extracted_type = parent.extracted_type();
        let prepared_type = parent.prepared_type(backend_marker);
        let parent_guards = parent.hygiene_guards();
        let extract_body = parent.extract_body();
        let prepare_children_body = parent.prepare_body();
        let write_children_body = parent.write_body();
        let transient_arg_const = transient_arg_name.map(|name| {
            quote! {
                const __GOM_TRANSIENT_ARGUMENT: ::std::option::Option<&'static str> =
                    ::std::option::Option::Some(#name);
            }
        });
        let adapter = quote! {
            enum #adapter_name {}

            #[allow(unused_imports)]
            use ::std::convert::{identity as __gom_tx, identity as hook_ctx};
            #parent_guards

            impl ::graphql_orm::__private::write_pipeline::GeneratedNestedCreateParent<#backend_marker> for #adapter_name {
                type Row = #struct_name;
                type GraphqlInput = #graphql_create_input;
                type ExtractedChildren = #extracted_type;
                type PreparedChildren = #prepared_type;

                const __GOM_INPUT_ARG_NAME: &'static str = #input_arg_name;
                #transient_arg_const

                fn __gom_extract_nested_children(
                    input: Self::GraphqlInput,
                ) -> (#create_input, Self::ExtractedChildren, usize) {
                    #extract_body
                }

                #[allow(unused_variables)]
                fn __gom_create_client_supplied(
                    input: &#create_input,
                ) -> ::graphql_orm::async_graphql::Result<::std::collections::HashSet<&'static str>> {
                    #pre_transform_checks
                    #create_client_supplied
                    ::std::result::Result::Ok(__gom_client_supplied)
                }

                fn __gom_create_input_key_id(
                    created_pk: &#create_key_type,
                ) -> (::std::string::String, impl ::std::marker::Send) {
                    #create_hook_input_key_id
                }

                fn __gom_created_row_key_id(
                    entity: &Self::Row,
                ) -> (::std::string::String, impl ::std::marker::Send) {
                    #create_hook_row_key_id
                }

                #[allow(unused_variables)]
                async fn __gom_prepare_children<'a, 'p, 'ctx>(
                    ctx: &'a ::graphql_orm::async_graphql::Context<'ctx>,
                    __gom_prepare: &'a mut ::graphql_orm::__private::write_pipeline::NestedCreatePrepareContext<'p, 'ctx, #backend_marker>,
                    input: &'a #create_input,
                    created_pk: &'a #create_key_type,
                    __gom_children: Self::ExtractedChildren,
                ) -> ::graphql_orm::async_graphql::Result<Self::PreparedChildren> {
                    #prepare_children_body
                }

                async fn __gom_write_children<'a, 'tx, 'ctx>(
                    ctx: &'a ::graphql_orm::async_graphql::Context<'_>,
                    __gom_tx: &'a mut ::graphql_orm::__private::write_pipeline::NestedCreateWriteContext<'tx, 'ctx, #backend_marker>,
                    entity: &'a Self::Row,
                    __gom_prepared: Self::PreparedChildren,
                ) -> ::graphql_orm::async_graphql::Result<()> {
                    #write_children_body
                }
            }
        };
        if has_transient_input {
            quote! {
                // The state is the first binding, so it drops after the row.
                // Output authorization runs while both are alive.
                let (__gom_write, entity, db) = {
                    #adapter
                    ::graphql_orm::__private::write_pipeline::__run_generated_nested_create_with_transient::<#adapter_name, #backend_marker>(
                        ctx,
                        #create_scope_arguments,
                        input,
                        move |hook_ctx| {
                            #transient_store
                            ::std::result::Result::Ok(())
                        },
                        &__gom_outcome,
                    ).await?
                };
            }
        } else {
            quote! {
                // The state is the first binding, so it drops after the row.
                // Output authorization runs while both are alive.
                let (__gom_write, entity, db) = {
                    #adapter
                    ::graphql_orm::__private::write_pipeline::__run_generated_nested_create::<#adapter_name, #backend_marker>(
                        ctx,
                        #create_scope_arguments,
                        input,
                        &__gom_outcome,
                    ).await?
                };
            }
        }
    } else if generates_public_create {
        let insert = prepare_insert;
        let adapter_name = quote::format_ident!("__Gom{}CreateAdapter", struct_name);
        let nested_child_guard = nested_child_only.is_some().then(|| {
            quote! {
                #[allow(unused_imports)]
                use ::std::convert::identity as __gom_nested;
            }
        });
        let adapter = quote! {
            // Keep the key type private even when the entity is public.
            // The enum is local to the resolver, so a host item of the same
            // name in the deriving module does not collide with it.
            enum #adapter_name {}

            // These imports occupy the value namespace. A host const or unit
            // struct of the same name then cannot turn the parameters below
            // into constant patterns; the parameters bind over the imports.
            #[allow(unused_imports)]
            use ::std::convert::{identity as __gom_tx, identity as __gom_key};
            #nested_child_guard

            impl ::graphql_orm::__private::write_pipeline::GeneratedCreate<#backend_marker> for #adapter_name {
                type Row = #struct_name;
                type Input = #create_input;
                type Key = #create_key_type;

                const __GOM_INSERT_SQL: &'static str = #insert_sql;
                const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str] = &[#(#create_mutation_field_literals),*];

                #[allow(unused_variables)]
                fn __gom_create_client_supplied(
                    input: &Self::Input,
                ) -> ::graphql_orm::async_graphql::Result<::std::collections::HashSet<&'static str>> {
                    #pre_transform_checks
                    #create_client_supplied
                    ::std::result::Result::Ok(__gom_client_supplied)
                }

                #[allow(unused_mut, unused_variables, unused_imports)]
                async fn __gom_prepare_create<'a>(
                    ctx: &'a ::graphql_orm::async_graphql::Context<'_>,
                    db: &'a ::graphql_orm::db::Database<#backend_marker>,
                    mut input: &'a mut Self::Input,
                    __gom_client_supplied: &'a ::std::collections::HashSet<&'static str>,
                ) -> ::graphql_orm::async_graphql::Result<
                    ::graphql_orm::__private::write_pipeline::GeneratedCreateInsert<Self::Key>,
                > {
                    use ::graphql_orm::graphql::orm::SqlValue;
                    #nested_child_only
                    #insert
                    ::std::result::Result::Ok(::graphql_orm::__private::write_pipeline::GeneratedCreateInsert {
                        key: created_pk,
                        values: bind_values,
                    })
                }

                fn __gom_create_input_key_id(created_pk: &Self::Key) -> (::std::string::String, impl ::std::marker::Send) {
                    #create_hook_input_key_id
                }

                fn __gom_created_row_key_id(entity: &Self::Row) -> (::std::string::String, impl ::std::marker::Send) {
                    #create_hook_row_key_id
                }

                async fn __gom_read_created_row<'a>(
                    __gom_tx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    __gom_key: &'a Self::Key,
                ) -> ::graphql_orm::Result<::std::option::Option<Self::Row>> {
                    #struct_name::__gom_fetch_created_by_id_on(__gom_tx, __gom_key).await
                }

                async fn __gom_queue_create_event<'a>(
                    entity: &'a Self::Row,
                    __gom_tx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                ) -> ::graphql_orm::Result<()> {
                    #struct_name::__gom_queue_changed_event(
                        __gom_tx,
                        ::graphql_orm::graphql::orm::ChangeAction::Created,
                        #create_graphql_event_entity,
                    ).await
                }
            }
        };
        if has_transient_input {
            quote! {
                ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)?;
                #transient_default_check
                // The state is the first binding, so it drops after the row.
                // Output authorization and notification run while both are alive.
                // `__gom_write` is the create resolver's pre-existing binding.
                let (__gom_write, entity, db) = {
                    #adapter
                    ::graphql_orm::__private::write_pipeline::__run_generated_create_with_transient::<#adapter_name, #backend_marker>(
                        ctx,
                        #create_scope_arguments,
                        || input.into(),
                        move |hook_ctx| {
                            #transient_store
                            ::std::result::Result::Ok(())
                        },
                        &__gom_outcome,
                    ).await?
                };
            }
        } else {
            quote! {
                // The state is the first binding, so it drops after the row.
                // Output authorization and notification run while both are alive.
                // `__gom_write` is the create resolver's pre-existing binding.
                let (__gom_write, entity, db) = {
                    #adapter
                    ::graphql_orm::__private::write_pipeline::__run_generated_create::<#adapter_name, #backend_marker>(
                        ctx,
                        #create_scope_arguments,
                        || input.into(),
                        &__gom_outcome,
                    ).await?
                };
            }
        }
    } else {
        TokenStream::new()
    };
    let create_graphql_method = quote! {
        #[doc = #create_operation_description]
        #[graphql(name = #create_mutation_name, #create_requires_scopes #authenticated_directive)]
        async fn create(
            &self,
            ctx: &::graphql_orm::async_graphql::Context<'_>,
            #[graphql(name = #input_arg_name, desc = #input_arg_description)] input: #graphql_create_input,
            #transient_argument
        ) -> ::graphql_orm::async_graphql::Result<#result_type> {
            // The root's error reports what its write did (opt-in).
            let __gom_outcome = ::graphql_orm::graphql::errors::MutationOutcomeTracker::new();
            let __gom_result: ::graphql_orm::async_graphql::Result<#result_type> = async {
                #body
                let pool = db.pool();
                let result = {
                    #create_output_binding
                    #create_output_authorization
                    #result_type { success: true, error: ::std::option::Option::None, #result_error_code_none entity }
                };
                #notify_on_created
                ::std::result::Result::Ok(result)
            }.await;
            __gom_outcome.finish::<_, #backend_marker>(ctx, __gom_result)
        }
    };
    let create_graphql_method = if generates_public_create {
        create_graphql_method
    } else {
        quote! {}
    };
    (
        graphql_create_input_definition,
        create_graphql_method,
        nested_child_definition,
    )
}
