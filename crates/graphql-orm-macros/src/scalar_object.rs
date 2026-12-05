//! Thin output impls for entities whose generated resolvers read stored values,
//! spatial values, `RecordVersion`, or `NodeId`.
//!
//! Emits one static `ScalarObjectField<Self>` table shared by `OutputType` and
//! `ContainerType` — no dead private `async fn` getters and no per-field
//! closure monomorphizations (#677, #1030).

use proc_macro2::TokenStream;
use quote::quote;
use syn::Ident;

use crate::naming::async_graphql_rename;

pub(crate) struct Field {
    pub name: String,
    pub description: String,
    pub output_type: TokenStream,
    /// Expression reading from `this: &Self` returning
    /// `async_graphql::Result<wrapper_object::ScalarValue<'_>>`.
    pub read_this: TokenStream,
    /// `wrapper_object::ScalarFieldAuth` expression.
    pub auth: TokenStream,
}

pub(crate) fn expand(
    entity: &Ident,
    entity_description: &str,
    backend: &TokenStream,
    fields: &[Field],
) -> TokenStream {
    let table_entries = fields.iter().map(|field| {
        let Field {
            name,
            description,
            output_type,
            read_this,
            auth,
        } = field;
        // The Object derive trims the entire single generated doc string.
        let description = description.trim();
        quote! {
            ::graphql_orm::graphql::wrapper_object::ScalarObjectField {
                name: #name,
                description: ::std::option::Option::Some(#description),
                type_info: <#output_type as ::graphql_orm::async_graphql::OutputType>::create_type_info,
                auth: #auth,
                read: |this: &#entity| { #read_this },
            }
        }
    });
    let type_name = async_graphql_rename(&entity.to_string(), Some("PascalCase"));
    let description = entity_description.trim();

    quote! {
        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::graphql::wrapper_object::GeneratedScalarObjectFields for #entity {
            const FIELDS: &'static [::graphql_orm::graphql::wrapper_object::ScalarObjectField<Self>] = &[
                #(#table_entries),*
            ];
        }

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::resolver_utils::ContainerType for #entity {
            async fn resolve_field(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
            ) -> ::graphql_orm::async_graphql::ServerResult<
                ::std::option::Option<::graphql_orm::async_graphql::Value>,
            > {
                ::graphql_orm::graphql::wrapper_object::resolve_scalar_object::<#backend, Self>(
                    self,
                    ctx,
                    <Self as ::graphql_orm::graphql::wrapper_object::GeneratedScalarObjectFields>::FIELDS,
                )
                .await
            }

            async fn find_entity(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                params: &::graphql_orm::async_graphql::Value,
            ) -> ::graphql_orm::async_graphql::ServerResult<
                ::std::option::Option<::graphql_orm::async_graphql::Value>,
            > {
                ::graphql_orm::graphql::wrapper_object::find_unkeyed_entity(ctx, params)
            }
        }

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::OutputType for #entity {
            fn type_name() -> ::std::borrow::Cow<'static, ::std::primitive::str> {
                ::std::borrow::Cow::Borrowed(#type_name)
            }

            fn create_type_info(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::string::String {
                ::graphql_orm::graphql::wrapper_object::create_scalar_type_info::<Self>(
                    registry,
                    #type_name,
                    ::std::option::Option::Some(#description),
                    <Self as ::graphql_orm::graphql::wrapper_object::GeneratedScalarObjectFields>::FIELDS,
                )
            }

            async fn resolve(
                &self,
                ctx: &::graphql_orm::async_graphql::ContextSelectionSet<'_>,
                _field: &::graphql_orm::async_graphql::Positioned<
                    ::graphql_orm::async_graphql::parser::types::Field,
                >,
            ) -> ::graphql_orm::async_graphql::ServerResult<::graphql_orm::async_graphql::Value> {
                ::graphql_orm::async_graphql::resolver_utils::resolve_container(ctx, self).await
            }
        }

        impl ::graphql_orm::async_graphql::ObjectType for #entity {}
    }
}
