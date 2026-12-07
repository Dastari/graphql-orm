use super::{Hook, admit_nested_create_request, admit_request, admitted_request, write_entity};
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
    pub(in crate::operations) entity_name_lit: &'a str,
    pub(in crate::operations) struct_name: &'a syn::Ident,
    pub(in crate::operations) create_client_supplied: &'a TokenStream,
    pub(in crate::operations) created_key_init: &'a TokenStream,
    pub(in crate::operations) insert_sql: &'a str,
    pub(in crate::operations) create_policy_checks: &'a TokenStream,
    pub(in crate::operations) prepend_pk_bind: &'a TokenStream,
    pub(in crate::operations) insert_binds_graphql: &'a [TokenStream],
    pub(in crate::operations) create_mutation_field_literals: &'a [syn::LitStr],
    pub(in crate::operations) table_name: &'a str,
    pub(in crate::operations) created_key_id: &'a TokenStream,
    pub(in crate::operations) create_hook_input_key_id: &'a TokenStream,
    pub(in crate::operations) create_hook_row_key_id: &'a TokenStream,
    pub(in crate::operations) graphql_post_image_check: &'a TokenStream,
    pub(in crate::operations) create_graphql_entity_id: &'a TokenStream,
    pub(in crate::operations) create_graphql_event_entity: &'a TokenStream,
    pub(in crate::operations) create_output_binding: &'a TokenStream,
    pub(in crate::operations) create_output_authorization: &'a TokenStream,
    pub(in crate::operations) result_error_code_none: &'a TokenStream,
    pub(in crate::operations) notify_on_created: &'a TokenStream,
    pub(in crate::operations) generates_public_create: bool,
    pub(in crate::operations) nested_parent: Option<&'a Parent>,
    pub(in crate::operations) nested_child: Option<Child<'a>>,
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
        entity_name_lit,
        struct_name,
        create_client_supplied,
        created_key_init,
        insert_sql,
        create_policy_checks,
        prepend_pk_bind,
        insert_binds_graphql,
        create_mutation_field_literals,
        table_name,
        created_key_id,
        create_hook_input_key_id,
        create_hook_row_key_id,
        graphql_post_image_check,
        create_graphql_entity_id,
        create_graphql_event_entity,
        create_output_binding,
        create_output_authorization,
        result_error_code_none,
        notify_on_created,
        generates_public_create,
        nested_parent,
        nested_child,
        transient_argument,
        transient_default_check,
        transient_store,
        has_transient_input,
    } = input;
    let has_nested_parent = nested_parent.is_some();
    let nested_fields = nested_parent.map(Parent::fields);
    let nested_assertions = nested_parent.map(Parent::assertions);
    let nested_extract = nested_parent.map(Parent::extract);
    let prepare_children = nested_parent.map(|parent| parent.prepare(input_arg_name));
    let write_children = nested_parent.map(Parent::write);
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
    let entity = write_entity(struct_name);
    let request = admitted_request();
    let admit_parent = admit_request(struct_name, "Create", create_scope_arguments);
    // A child row is admitted through its parent's admission, under its own
    // field context, which carries the parent's request and database. It
    // enforces its entity's own create root.
    let admit_child = {
        let admit_request = admit_nested_create_request(struct_name);
        quote! {
            #entity
            #admit_request
            let __gom_authority = __gom_request
                .__admit_entity(ctx)
                .await?
                .into_authority();
        }
    };
    let rebind_insert = quote! { let sql = #struct_name::__gom_rebind_sql(#insert_sql, 1); };
    let prepare_insert = |rebind: &TokenStream| {
        quote! {
            #created_key_init
            #rebind
            let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
            #create_policy_checks
            #prepend_pk_bind
            #(#insert_binds_graphql)*
        }
    };
    let prepare_row = |check_binding: TokenStream, rebind: &TokenStream, in_transaction: bool| {
        let insert = prepare_insert(rebind);
        let run_transform = if in_transaction {
            quote! {
                {
                    let mut write_ctx = ::graphql_orm::graphql::orm::WriteInputContext::graphql_in_transaction(
                        ctx,
                        #entity_name_lit,
                        &mut hook_ctx,
                    );
                    db.run_before_create_with_context(
                        &mut write_ctx,
                        &mut input as &mut (dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync),
                    ).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
                }
            }
        } else {
            quote! {
                db.run_before_create(
                    ::std::option::Option::Some(ctx),
                    #entity_name_lit,
                    &mut input as &mut (dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync),
                ).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
            }
        };
        quote! {
            #create_client_supplied
            #run_transform
            #check_binding
            let __gom_client_supplied = &__gom_client_supplied;
            #insert
        }
    };
    let write_setup = quote! {
                let mutation_fields = [#(#create_mutation_field_literals),*];
                let mutation_changes = ::graphql_orm::graphql::orm::mutation_changes(&mutation_fields, &bind_values);
    };
    let write_row = |check_binding: TokenStream| {
        let before_hook = Hook {
            request: &request,
            phase: "Before",
            action: quote! { ::graphql_orm::graphql::orm::ChangeAction::Created },
            id: created_key_id.clone(),
            changes: quote! { mutation_changes.clone() },
            before_state: quote! { ::std::option::Option::None },
            after_state: quote! { ::std::option::Option::None },
        }
        .dispatch();
        let after_hook = Hook {
            request: &request,
            phase: "After",
            action: quote! { ::graphql_orm::graphql::orm::ChangeAction::Created },
            id: create_graphql_entity_id.clone(),
            changes: quote! { mutation_changes.clone() },
            before_state: quote! { ::std::option::Option::None },
            after_state: quote! { after_state },
        }
        .dispatch();
        quote! {
                    #before_hook.await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;

                    __gom_outcome.write_attempted();
                    hook_ctx.execute(&sql, &bind_values)
                        .await
                        .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;

                    let entity = #struct_name::__gom_fetch_created_by_id_on(&mut hook_ctx, &created_pk)
                        .await
                        .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?
                        .ok_or_else(|| ::graphql_orm::async_graphql::Error::new("Entity not found after creation"))?;
                    #check_binding
                    #graphql_post_image_check
                    let after_state = ::std::option::Option::Some(
                        ::graphql_orm::graphql::orm::entity_state_for_entity(&entity)
                            .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?
                    );

                    #after_hook.await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;

                    #struct_name::__gom_queue_changed_event(
                        &mut hook_ctx,
                        ::graphql_orm::graphql::orm::ChangeAction::Created,
                        #create_graphql_event_entity,
                    ).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
        }
    };
    let nested_child_definition = nested_child.map_or_else(TokenStream::new, |child| {
        let child_write_setup = quote! { #rebind_insert #write_setup };
        child.generate(
            ChildPipeline {
                struct_name,
                field_case_rule,
                table_name,
                backend_marker,
                create_mutation_name,
                input_arg_name,
                create_input,
                created_key_id,
                admit: &admit_child,
                entity: &entity,
                write_setup: &child_write_setup,
            },
            |check_binding| prepare_row(check_binding, &TokenStream::new(), false),
            write_row,
        )
    });

    let body = if has_nested_parent {
        let prepare_parent = prepare_row(TokenStream::new(), &rebind_insert, has_transient_input);
        let write_parent = write_row(TokenStream::new());

        if has_transient_input {
            quote! {
                ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)?;
                #transient_default_check
                use ::graphql_orm::graphql::orm::{DatabaseEntity, EntityQuery, FromSqlRow, SqlValue};

                #entity
                #admit_parent
                let __gom_write = __gom_request.__admit_entity(ctx).await?;
                let __gom_authority = __gom_write.authority();
                let db = __gom_write.db();
                #nested_extract
                let mut input: #create_input = input.into();
                let mut hook_ctx = __gom_write.begin(::graphql_orm::graphql::orm::TransactionMode::Default).await?;
                #transient_store
                if __gom_nested {
                    hook_ctx.__hold_events_until_commit();
                }
                let __gom_write_result = async {
                    #prepare_parent
                    #prepare_children
                    #write_setup
                    #write_parent
                    #write_children
                    ::std::result::Result::<_, ::graphql_orm::async_graphql::Error>::Ok(entity)
                }.await;
                let entity = match __gom_write_result {
                    ::std::result::Result::Ok(entity) => entity,
                    ::std::result::Result::Err(error) => {
                        ::graphql_orm::db::log_failed_rollback(hook_ctx.rollback().await);
                        return ::std::result::Result::Err(error);
                    }
                };
                hook_ctx.commit_and_emit_tracked(::std::option::Option::Some(&__gom_outcome)).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
            }
        } else {
            let nested_execute = quote! {
                if __gom_nested {
                    hook_ctx.__hold_events_until_commit();
                }
                let __gom_write_result = async {
                    #write_parent
                    #write_children
                    ::std::result::Result::<_, ::graphql_orm::async_graphql::Error>::Ok(entity)
                }.await;
                let entity = match __gom_write_result {
                    ::std::result::Result::Ok(entity) => entity,
                    ::std::result::Result::Err(error) => {
                        ::graphql_orm::db::log_failed_rollback(hook_ctx.rollback().await);
                        return ::std::result::Result::Err(error);
                    }
                };
            };
            quote! {
                ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)?;
                use ::graphql_orm::graphql::orm::{DatabaseEntity, EntityQuery, FromSqlRow, SqlValue};

                #entity
                #admit_parent
                let __gom_write = __gom_request.__admit_entity(ctx).await?;
                let __gom_authority = __gom_write.authority();
                let db = __gom_write.db();
                #nested_extract
                let mut input: #create_input = input.into();
                #prepare_parent
                #prepare_children
                #write_setup
                let mut hook_ctx = __gom_write.begin(::graphql_orm::graphql::orm::TransactionMode::Default).await?;
                #nested_execute
                hook_ctx.commit_and_emit_tracked(::std::option::Option::Some(&__gom_outcome)).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
            }
        }
    } else if generates_public_create {
        let insert = prepare_insert(&TokenStream::new());
        let adapter_name = quote::format_ident!("__Gom{}CreateAdapter", struct_name);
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

            impl ::graphql_orm::__private::write_pipeline::GeneratedCreate<#backend_marker> for #adapter_name {
                type Row = #struct_name;
                type Input = #create_input;
                type Key = #create_key_type;

                const __GOM_INSERT_SQL: &'static str = #insert_sql;
                const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str] = &[#(#create_mutation_field_literals),*];

                #[allow(unused_variables)]
                fn __gom_create_client_supplied(input: &Self::Input) -> ::std::collections::HashSet<&'static str> {
                    #create_client_supplied
                    __gom_client_supplied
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
