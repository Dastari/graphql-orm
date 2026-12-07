use proc_macro2::TokenStream;
use quote::{format_ident, quote};

pub(in crate::operations) struct ResolverInput<'a> {
    pub(in crate::operations) upsert_operation_description: &'a str,
    pub(in crate::operations) upsert_mutation_name: &'a str,
    pub(in crate::operations) upsert_requires_scopes: &'a TokenStream,
    pub(in crate::operations) authenticated_directive: &'a TokenStream,
    pub(in crate::operations) input_arg_name: &'a str,
    pub(in crate::operations) input_arg_description: &'a str,
    pub(in crate::operations) graphql_create_input: &'a syn::Ident,
    pub(in crate::operations) upsert_result_type: &'a syn::Ident,
    pub(in crate::operations) upsert_scope_arguments: &'a TokenStream,
    pub(in crate::operations) backend_marker: &'a TokenStream,
    pub(in crate::operations) struct_name: &'a syn::Ident,
    pub(in crate::operations) create_input: &'a syn::Ident,
    pub(in crate::operations) upsert_key_columns: &'a [String],
    pub(in crate::operations) create_client_supplied: &'a TokenStream,
    pub(in crate::operations) pre_transform_checks: &'a TokenStream,
    pub(in crate::operations) notify_on_created: &'a TokenStream,
    pub(in crate::operations) notify_on_updated: &'a TokenStream,
    pub(in crate::operations) mutation_output_release: &'a TokenStream,
    pub(in crate::operations) generates_public_upsert: bool,
    /// Principal-bound conflict keys `(field_name, binding_type, mssql_type)` (#908).
    pub(in crate::operations) bound_keys: &'a [(syn::Ident, syn::Type, Option<String>)],
    /// Declared SQL Server physical type of the primary key, if any.
    pub(in crate::operations) primary_key_mssql_type: Option<&'a str>,
    /// GraphQL argument name of the transient input, if any.
    pub(in crate::operations) transient_arg_name: Option<&'a str>,
    /// The typed transient argument, with its trailing comma.
    pub(in crate::operations) transient_argument: &'a TokenStream,
    /// Stores the transient argument on `__gom_tx`.
    pub(in crate::operations) transient_store: &'a TokenStream,
    /// Whether the `Before` hook may acknowledge without writing.
    pub(in crate::operations) acknowledge: bool,
}

/// The upsert root field, and the item-level lookup the runtime's target
/// admission runs for it.
pub(in crate::operations) fn resolver(input: ResolverInput<'_>) -> (TokenStream, TokenStream) {
    let ResolverInput {
        upsert_operation_description,
        upsert_mutation_name,
        upsert_requires_scopes,
        authenticated_directive,
        input_arg_name,
        input_arg_description,
        graphql_create_input,
        upsert_result_type,
        upsert_scope_arguments,
        backend_marker,
        struct_name,
        create_input,
        upsert_key_columns,
        create_client_supplied,
        pre_transform_checks,
        notify_on_created,
        notify_on_updated,
        mutation_output_release,
        generates_public_upsert,
        bound_keys,
        primary_key_mssql_type,
        transient_arg_name,
        transient_argument,
        transient_store,
        acknowledge,
    } = input;
    if !generates_public_upsert {
        return (quote! {}, quote! {});
    }
    let lookup = quote! {
        impl ::graphql_orm::graphql::orm::GeneratedUpsertLookup for #struct_name {
            type Input = #create_input;

            fn __gom_upsert_lookup<'a, 'tx: 'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'tx, #backend_marker>,
                input: &'a Self::Input,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<(
                ::std::option::Option<Self>,
                ::std::vec::Vec<(&'static str, ::graphql_orm::graphql::orm::SqlValue)>,
            )>> {
                ::std::boxed::Box::pin(async move {
                    let bind_values = Self::__gom_upsert_key_values(input)?;
                    let row = Self::__gom_fetch_by_upsert_key_on(hook_ctx, &bind_values).await?;
                    let key = ::std::iter::Iterator::collect(::std::iter::Iterator::zip(
                        ::std::iter::IntoIterator::into_iter([#(#upsert_key_columns),*]),
                        bind_values,
                    ));
                    ::std::result::Result::Ok((row, key))
                })
            }
        }
    };
    let adapter_name = format_ident!("__Gom{}UpsertAdapter", struct_name);
    let acknowledge_const = acknowledge.then(|| {
        quote! { const __GOM_UPSERT_ACKNOWLEDGE: bool = true; }
    });
    let transient_arg_const = transient_arg_name.map(|name| {
        quote! {
            const __GOM_TRANSIENT_ARGUMENT: ::std::option::Option<&'static str> =
                ::std::option::Option::Some(#name);
        }
    });
    let (bound_keys_type, has_bound_keys_const, bound_key_methods, bound_key_guards) = if bound_keys
        .is_empty()
    {
        (
            quote! { () },
            quote! {},
            quote! {
                fn __gom_resolve_principal_keys(
                    _: &::graphql_orm::async_graphql::Context<'_>,
                ) -> ::graphql_orm::async_graphql::Result<()> {
                    ::std::result::Result::Ok(())
                }
            },
            quote! {},
        )
    } else {
        let idents: Vec<_> = (0..bound_keys.len())
            .map(|index| format_ident!("__gom_bound_key_{index}"))
            .collect();
        let bindings: Vec<_> = bound_keys.iter().map(|(_, binding, _)| binding).collect();
        let fields: Vec<_> = bound_keys.iter().map(|(field, _, _)| field).collect();
        let member_mismatches: Vec<_> = bound_keys
            .iter()
            .zip(&idents)
            .map(|((field, _, mssql_type), ident)| {
                super::super::mssql_temporal_identity_mismatch_on_tx(
                    mssql_type.as_deref(),
                    quote! { __gom_tx },
                    quote! { __gom_row.#field },
                    quote! { *#ident },
                )
            })
            .collect();
        let created_event_id_method = primary_key_mssql_type
            .filter(|sql_type| crate::entity::is_mssql_temporal_type(sql_type))
            .map(|sql_type| {
                let mismatch = super::super::mssql_temporal_identity_mismatch_on_tx(
                    Some(sql_type),
                    quote! { __gom_tx },
                    quote! { __gom_written_id },
                    quote! { __gom_expected_id },
                );
                quote! {
                    #[allow(unused_variables)]
                    async fn __gom_matches_created_event_id<'a>(
                        __gom_tx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                        __gom_written_id: &'a str,
                        __gom_expected_id: &'a str,
                    ) -> ::graphql_orm::async_graphql::Result<bool> {
                        ::std::result::Result::Ok(!(#mismatch))
                    }
                }
            });
        (
            quote! { (#(<#bindings as ::graphql_orm::graphql::orm::PrincipalKeyBinding>::Key,)*) },
            quote! { const __GOM_HAS_BOUND_KEYS: bool = true; },
            quote! {
                fn __gom_resolve_principal_keys(
                    ctx: &::graphql_orm::async_graphql::Context<'_>,
                ) -> ::graphql_orm::async_graphql::Result<Self::BoundKeys> {
                    ::std::result::Result::Ok((
                        #(::graphql_orm::graphql::orm::__bind_principal_key::<#bindings>(ctx)?,)*
                    ))
                }

                fn __gom_assign_principal_keys(
                    __gom_keys: &Self::BoundKeys,
                    input: &mut #create_input,
                ) -> ::graphql_orm::async_graphql::Result<()> {
                    let (#(#idents,)*) = __gom_keys;
                    #(input.#fields = ::std::clone::Clone::clone(#idents);)*
                    ::std::result::Result::Ok(())
                }

                #[allow(unused_variables)]
                async fn __gom_matches_principal_keys<'a>(
                    __gom_tx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    __gom_keys: &'a Self::BoundKeys,
                    __gom_row: &'a Self::Row,
                ) -> ::graphql_orm::async_graphql::Result<bool> {
                    let (#(#idents,)*) = __gom_keys;
                    ::std::result::Result::Ok(!(false #(|| #member_mismatches)*))
                }

                #created_event_id_method
            },
            quote! {
                #[allow(unused_imports)]
                use ::std::convert::{identity as __gom_keys, identity as __gom_row, identity as __gom_written_id, identity as __gom_expected_id #(, identity as #idents)*};
            },
        )
    };
    let notify_written = if notify_on_created.is_empty() && notify_on_updated.is_empty() {
        quote! {}
    } else {
        quote! {
            let pool = db.pool();
            match action {
                ::graphql_orm::graphql::orm::ChangeAction::Created => {
                    #notify_on_created
                }
                ::graphql_orm::graphql::orm::ChangeAction::Updated => {
                    #notify_on_updated
                }
                ::graphql_orm::graphql::orm::ChangeAction::Deleted => {}
            }
        }
    };
    let transient_closure = if transient_store.is_empty() {
        quote! { |_| ::std::result::Result::Ok(()) }
    } else {
        quote! {
            |__gom_tx| {
                #transient_store
                ::std::result::Result::Ok(())
            }
        }
    };
    let method = quote! {
        #[doc = #upsert_operation_description]
        #[graphql(name = #upsert_mutation_name, #upsert_requires_scopes #authenticated_directive)]
        async fn upsert(
            &self,
            ctx: &::graphql_orm::async_graphql::Context<'_>,
            #[graphql(name = #input_arg_name, desc = #input_arg_description)] input: #graphql_create_input,
            #transient_argument
        ) -> ::graphql_orm::async_graphql::Result<#upsert_result_type> {
            // The root's error reports what its write did (opt-in).
            let __gom_outcome = ::graphql_orm::graphql::errors::MutationOutcomeTracker::new();
            let __gom_result: ::graphql_orm::async_graphql::Result<#upsert_result_type> = async {
                // Keep the state binding first so it drops after notification and output release.
                let (__gom_write, __gom_upsert) = {
                    enum #adapter_name {}

                    #[allow(unused_imports)]
                    use ::std::convert::identity as __gom_tx;
                    #bound_key_guards

                    impl ::graphql_orm::__private::write_pipeline::GeneratedUpsert<#backend_marker> for #adapter_name {
                        type Row = #struct_name;
                        type BoundKeys = #bound_keys_type;

                        #acknowledge_const
                        #has_bound_keys_const
                        #transient_arg_const

                        #[allow(unused_variables)]
                        fn __gom_upsert_client_supplied(
                            input: &#create_input,
                        ) -> ::graphql_orm::async_graphql::Result<::std::collections::HashSet<&'static str>> {
                            #pre_transform_checks
                            #create_client_supplied
                            ::std::result::Result::Ok(__gom_client_supplied)
                        }

                        #bound_key_methods
                    }

                    ::graphql_orm::__private::write_pipeline::__run_generated_upsert::<
                        #adapter_name,
                        #backend_marker,
                    >(
                        ctx,
                        #upsert_scope_arguments,
                        || input.into(),
                        #transient_closure,
                        &__gom_outcome,
                    )
                    .await?
                };
                let (mut result, db) = match __gom_upsert {
                    ::graphql_orm::__private::write_pipeline::GeneratedUpsertOutcome::Unchanged {
                        row: existing,
                        db,
                    } => (#upsert_result_type::unchanged(existing), db),
                    ::graphql_orm::__private::write_pipeline::GeneratedUpsertOutcome::Written {
                        action,
                        row: entity,
                        db,
                    } => {
                        #notify_written
                        (#upsert_result_type::ok(action, entity), db)
                    }
                };
                #mutation_output_release
                ::std::result::Result::Ok(result)
            }
            .await;
            __gom_outcome.finish::<_, #backend_marker>(ctx, __gom_result)
        }
    };
    (method, lookup)
}
