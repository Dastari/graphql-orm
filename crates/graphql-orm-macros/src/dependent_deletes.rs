//! Opt-in dependent-delete trait implementations delegating to the runtime
//! write pipeline (`graphql_orm::__private::write_pipeline`).
use crate::{
    backend::{BackendKind, backend_marker_tokens, resolve_backend},
    entity::{is_option_type, parse_entity_metadata, parse_field_metadata},
};
use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::spanned::Spanned;

pub(crate) struct EmitInput<'a> {
    pub(crate) mutations_struct: &'a syn::Ident,
    pub(crate) delete_scope_arguments: &'a TokenStream,
    pub(crate) update_scope_arguments: &'a TokenStream,
    pub(crate) principal_key_update_reset: &'a TokenStream,
    pub(crate) update_assignments_graphql_call: &'a TokenStream,
    pub(crate) updated_at_assignment: &'a TokenStream,
    pub(crate) version_assignment: &'a TokenStream,
    pub(crate) has_notify_handler: bool,
    pub(crate) notify_on_deleted: &'a TokenStream,
    pub(crate) notify_on_updated: &'a TokenStream,
    pub(crate) update_transient_arg_name: Option<&'a str>,
}

/// Validate all compile-time invariants of `#[graphql_entity(dependent_deletes)]`.
///
/// Runs before the early `!full_write_surface` return in `operations.rs` so
/// unsupported shapes (composite keys, MSSQL, append-only, schema-only, or
/// zero publicly writable update fields) emit their exact diagnostics.
pub(crate) fn validate(input: &syn::DeriveInput, generates_public_update: bool) -> syn::Result<()> {
    let meta = parse_entity_metadata(&input.attrs)?;
    if !meta.dependent_deletes {
        return Ok(());
    }
    let error = |message| syn::Error::new(input.span(), message);
    if meta.mutation_shapes.as_ref().is_some_and(|shapes| {
        !shapes.iter().any(|s| s == "delete") || !shapes.iter().any(|s| s == "update")
    }) {
        return Err(error(
            "dependent_deletes requires enabled direct delete and update mutation shapes",
        ));
    }
    if meta
        .mutation_shapes
        .as_ref()
        .is_some_and(|shapes| shapes.iter().any(|shape| shape == "delete_many"))
    {
        return Err(error(
            "dependent_deletes disables delete_many; use bounded single-row deletes",
        ));
    }
    let backend = resolve_backend(meta.backend.as_ref(), input.span(), "dependent_deletes")?;
    if backend == BackendKind::Mssql {
        return Err(error(
            "dependent_deletes supports SQLite and PostgreSQL only; MSSQL is unsupported",
        ));
    }
    if meta.append_only || meta.schema_only {
        return Err(error(
            "dependent_deletes requires writable GraphQL entities",
        ));
    }
    let syn::Data::Struct(data) = &input.data else {
        return Err(error("dependent_deletes requires a struct"));
    };
    let mut keys = Vec::new();
    for f in &data.fields {
        if parse_field_metadata(f)?.is_primary_key {
            keys.push(f);
        }
    }
    if keys.len() != 1 {
        return Err(error(
            "dependent_deletes requires a single-column primary key; composite keys are unsupported",
        ));
    }
    if keys[0].ident.is_none() {
        return Err(error(
            "dependent_deletes requires a named primary-key field",
        ));
    }
    for f in &data.fields {
        let m = parse_field_metadata(f)?;
        if m.relation_from_fields.as_ref().is_some_and(|f| f.len() > 1)
            || m.relation_to_fields.as_ref().is_some_and(|f| f.len() > 1)
        {
            return Err(error(
                "dependent_deletes does not support composite-key relations",
            ));
        }
    }
    if !generates_public_update {
        return Err(error(
            "dependent_deletes requires the generated update mutation, but the entity has no publicly writable update field (each non-key column is a managed timestamp, skip_input or write = false), so no UpdateInput or update/update_many mutation is generated",
        ));
    }
    Ok(())
}

/// Emit `StaticDeleteEntity`, `GeneratedDependentWrite`, optional
/// post-commit notification forwarding on `#mutations_struct`, and
/// parent opt-in trait assertions directly without re-parsing generated output.
pub(crate) fn emit(input: &syn::DeriveInput, args: EmitInput<'_>) -> syn::Result<TokenStream> {
    let meta = parse_entity_metadata(&input.attrs)?;
    if !meta.dependent_deletes {
        return Ok(TokenStream::new());
    }
    let error = |message| syn::Error::new(input.span(), message);
    let backend = resolve_backend(meta.backend.as_ref(), input.span(), "dependent_deletes")?;
    let syn::Data::Struct(data) = &input.data else {
        return Err(error("dependent_deletes requires a struct"));
    };
    let mut keys = Vec::new();
    for f in &data.fields {
        if parse_field_metadata(f)?.is_primary_key {
            keys.push(f);
        }
    }
    let pk = keys
        .first()
        .and_then(|field| field.ident.as_ref())
        .ok_or_else(|| error("dependent_deletes requires a named primary-key field"))?;
    let name = &input.ident;
    let marker = backend_marker_tokens(backend);

    let mut parent_assertions = Vec::new();
    for field in &data.fields {
        let relation = parse_field_metadata(field)?;
        if relation.is_relation
            && (!relation.relation_multiple || relation.relation_emit_foreign_key == Some(true))
            && matches!(
                relation.relation_on_delete.as_deref(),
                Some("cascade" | "set_null")
            )
        {
            let parent: syn::Type =
                syn::parse_str(relation.relation_target.as_deref().ok_or_else(|| {
                    error(
                        "dependent_deletes requires a declared parent target for cascade/set_null",
                    )
                })?)?;
            // A trait obligation, not a textual lookup: this works for parent
            // models imported from another crate and for recursive models.
            parent_assertions.push(quote_spanned! { field.span() =>
                const _: () = {
                    fn __gom_declared_cascade_or_set_null_parent_must_opt_in<P: ::graphql_orm::graphql::orm::StaticDeleteEntity<#marker>>() {}
                    fn __gom_check_parent() {
                        __gom_declared_cascade_or_set_null_parent_must_opt_in::<#parent>();
                    }
                };
            });
        }
    }

    let mut null_fields = Vec::new();
    for f in &data.fields {
        let m = parse_field_metadata(f)?;
        let ident = f
            .ident
            .as_ref()
            .ok_or_else(|| error("dependent_deletes requires named fields"))?;
        if m.is_relation
            || m.skip_db
            || m.is_primary_key
            || !is_option_type(&f.ty)
            || !m.write
            || m.timestamp_behavior(&ident.to_string()).exclude_input
            || (m.skip_input && !m.input_only)
        {
            continue;
        }
        // Physical metadata owns column naming. Input members remain Rust names.
        let rust = ident.to_string();
        null_fields.push(quote! {
            if <Self as ::graphql_orm::graphql::orm::Entity>::metadata().fields.iter().any(|f| f.rust_name == #rust && f.name == column) {
                input.#ident = ::std::option::Option::Some(::std::option::Option::None);
                matched = true;
            }
        });
    }

    let EmitInput {
        mutations_struct,
        delete_scope_arguments,
        update_scope_arguments,
        principal_key_update_reset,
        update_assignments_graphql_call,
        updated_at_assignment,
        version_assignment,
        has_notify_handler,
        notify_on_deleted,
        notify_on_updated,
        update_transient_arg_name,
    } = args;

    // Emit the post-commit notification forwarder inside `impl #mutations_struct`
    // so `notify_with = "Self::..."` resolves naturally to the mutation root.
    let (notify_impl, notify_method) = if has_notify_handler {
        (
            quote! {
                impl #mutations_struct {
                    #[allow(unused_variables)]
                    async fn __gom_notify_dependent(
                        ctx: &::graphql_orm::async_graphql::Context<'_>,
                        db: &::graphql_orm::db::Database<#marker>,
                        entity: #name,
                        action: ::graphql_orm::graphql::orm::ChangeAction,
                    ) -> ::graphql_orm::async_graphql::Result<()> {
                        let pool = db.pool();
                        match action {
                            ::graphql_orm::graphql::orm::ChangeAction::Deleted => { #notify_on_deleted }
                            ::graphql_orm::graphql::orm::ChangeAction::Updated => { #notify_on_updated }
                            _ => {}
                        }
                        ::std::result::Result::Ok(())
                    }
                }
            },
            quote! {
                async fn __gom_dependent_notify<'a>(
                    self,
                    ctx: &'a ::graphql_orm::async_graphql::Context<'_>,
                    db: &'a ::graphql_orm::db::Database<#marker>,
                    action: ::graphql_orm::graphql::orm::ChangeAction,
                ) -> ::graphql_orm::async_graphql::Result<()> {
                    #mutations_struct::__gom_notify_dependent(ctx, db, self, action).await
                }
            },
        )
    } else {
        (quote! {}, quote! {})
    };

    let update_transient_const = match update_transient_arg_name {
        Some(arg) => quote! { ::std::option::Option::Some(#arg) },
        None => quote! { ::std::option::Option::None },
    };

    let delete_scope_method = if delete_scope_arguments.to_string().trim() == "& []" {
        quote! {}
    } else {
        quote! {
            fn __gom_dependent_delete_scope_arguments(&self) -> ::std::vec::Vec<(&'static str, ::std::string::String)> {
                let id = self.#pk.clone();
                ::std::iter::Iterator::collect(
                    ::std::iter::Iterator::map(
                        <[(&'static str, &str)]>::iter(#delete_scope_arguments),
                        |(k, v)| (*k, ::std::borrow::ToOwned::to_owned(*v)),
                    ),
                )
            }
        }
    };

    let update_scope_method = if update_scope_arguments.to_string().trim() == "& []" {
        quote! {}
    } else {
        quote! {
            fn __gom_dependent_update_scope_arguments(&self) -> ::std::vec::Vec<(&'static str, ::std::string::String)> {
                let id = self.#pk.clone();
                ::std::iter::Iterator::collect(
                    ::std::iter::Iterator::map(
                        <[(&'static str, &str)]>::iter(#update_scope_arguments),
                        |(k, v)| (*k, ::std::borrow::ToOwned::to_owned(*v)),
                    ),
                )
            }
        }
    };

    let reset_principal_keys_method = if principal_key_update_reset.is_empty() {
        quote! {}
    } else {
        quote! {
            fn __gom_dependent_reset_principal_keys(input: &mut <Self as ::graphql_orm::graphql::orm::GeneratedUpdate>::Input) {
                #principal_key_update_reset
            }
        }
    };

    Ok(quote! {
        #(#parent_assertions)*
        #notify_impl
        impl ::graphql_orm::__private::write_pipeline::GeneratedDependentWrite<#marker> for #name {
            const __GOM_HAS_NOTIFY: bool = #has_notify_handler;
            const __GOM_UPDATE_TRANSIENT_ARGUMENT: ::std::option::Option<&'static str> = #update_transient_const;
            const __GOM_DEPENDENT_UPDATE_FIELDS: &'static [::graphql_orm::graphql::orm::GeneratedUpdateField<<Self as ::graphql_orm::graphql::orm::GeneratedUpdate>::Input>] = Self::__GOM_UPDATE_FIELDS;

            fn __gom_dependent_key(&self) -> ::graphql_orm::graphql::orm::SqlValue {
                Self::__gom_key_values(&self.#pk).remove(0)
            }

            #delete_scope_method
            #update_scope_method

            #[allow(unused_mut)]
            fn __gom_dependent_null_input(
                nulls: ::std::vec::Vec<::std::string::String>,
            ) -> ::graphql_orm::async_graphql::Result<<Self as ::graphql_orm::graphql::orm::GeneratedUpdate>::Input> {
                let mut input = <<Self as ::graphql_orm::graphql::orm::GeneratedUpdate>::Input as ::std::default::Default>::default();
                for column in nulls {
                    let mut matched = false;
                    #(#null_fields)*
                    if !matched {
                        return ::std::result::Result::Err(::graphql_orm::async_graphql::Error::new("Dependent delete refused"));
                    }
                }
                ::std::result::Result::Ok(input)
            }

            #reset_principal_keys_method

            #[allow(unused_imports)]
            fn __gom_dependent_build_update_assignments(
                input: &<Self as ::graphql_orm::graphql::orm::GeneratedUpdate>::Input,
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

            #notify_method
        }
        impl ::graphql_orm::graphql::orm::StaticDeleteEntity<#marker> for #name {
            fn select<'a>(
                tx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #marker>,
                column_sql: &'a str,
                value: ::graphql_orm::graphql::orm::SqlValue,
                limit: usize,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::async_graphql::Result<::std::vec::Vec<::graphql_orm::graphql::orm::StaticDeleteRow>>> {
                ::std::boxed::Box::pin(
                    ::graphql_orm::__private::write_pipeline::__select_dependent_rows::<Self, #marker>(
                        tx,
                        column_sql,
                        value,
                        limit,
                    ),
                )
            }
            fn prepare<'a>(
                ctx: &'a ::graphql_orm::async_graphql::Context<'_>,
                tx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #marker>,
                row: ::graphql_orm::graphql::orm::StaticDeleteRow,
                nulls: ::std::vec::Vec<::std::string::String>,
                expected: ::std::option::Option<i64>,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::async_graphql::Result<::graphql_orm::graphql::orm::StaticWriteResult<::std::boxed::Box<dyn ::graphql_orm::graphql::orm::StaticPreparedWrite<#marker>>>>> {
                ::std::boxed::Box::pin(
                    ::graphql_orm::__private::write_pipeline::__prepare_dependent_write::<Self, #marker>(
                        ctx,
                        tx,
                        row,
                        nulls,
                        expected,
                    ),
                )
            }
        }
    })
}
