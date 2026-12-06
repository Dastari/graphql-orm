//! Thin output impls for entities whose generated resolvers read stored values,
//! spatial values, `RecordVersion`, `NodeId`, or `derived_scalar` expressions.
//!
//! Emits one static field table shared by `OutputType` and `ContainerType` —
//! no dead private `async fn` getters and no per-field closure
//! monomorphizations (#677, #1030).

use proc_macro2::TokenStream;
use quote::quote;
use syn::Ident;

use crate::naming::async_graphql_rename;

pub(crate) enum FieldAuth {
    /// Stored field, spatial field, or managed `RecordVersion` (`ScalarFieldPolicy` expression).
    Field(TokenStream),
    /// Generated global `NodeId` field.
    NodeId {
        entity: TokenStream,
        disclosed: Vec<String>,
    },
    /// Server-derived scalar field backed by referenced persisted columns.
    DerivedScalar {
        entity: TokenStream,
        field: String,
        key: TokenStream,
        sources: Vec<(String, TokenStream)>,
    },
}

pub(crate) struct Field {
    pub name: String,
    pub description: String,
    pub output_type: TokenStream,
    /// Expression reading from `this: &Self` (and `ctx: &Context<'_>` when
    /// `uses_context` is true) returning
    /// `async_graphql::Result<wrapper_object::ScalarValue<'_>>`.
    pub read_this: TokenStream,
    pub auth: FieldAuth,
}

impl Field {
    fn requires_context_table(&self) -> bool {
        matches!(self.auth, FieldAuth::DerivedScalar { .. })
    }
}

pub(crate) fn expand(
    entity: &Ident,
    entity_description: &str,
    backend: &TokenStream,
    fields: &[Field],
) -> TokenStream {
    let type_name = async_graphql_rename(&entity.to_string(), Some("PascalCase"));
    let description = entity_description.trim();

    if fields.iter().any(Field::requires_context_table) {
        let table_entries = fields.iter().map(|field| {
            let Field {
                name,
                description,
                output_type,
                read_this,
                auth,
            } = field;
            let description = description.trim();
            let auth_tokens = match auth {
                FieldAuth::Field(policy) => quote! {
                    ::graphql_orm::__private::scalar_object::ContextScalarFieldAuth::Field(#policy)
                },
                FieldAuth::NodeId { entity, disclosed } => quote! {
                    ::graphql_orm::__private::scalar_object::ContextScalarFieldAuth::NodeId {
                        entity: #entity,
                        disclosed: &[#(#disclosed),*],
                    }
                },
                FieldAuth::DerivedScalar {
                    entity,
                    field,
                    key,
                    sources,
                } => {
                    let source_entries = sources.iter().map(|(src_api, src_policy)| {
                        quote! { (#src_api, #src_policy) }
                    });
                    quote! {
                        ::graphql_orm::__private::scalar_object::ContextScalarFieldAuth::DerivedScalar {
                            entity: #entity,
                            field: #field,
                            key: #key,
                            sources: &[#(#source_entries),*],
                        }
                    }
                }
            };
            quote! {
                ::graphql_orm::__private::scalar_object::ContextScalarObjectField {
                    name: #name,
                    description: ::std::option::Option::Some(#description),
                    type_info: <#output_type as ::graphql_orm::async_graphql::OutputType>::create_type_info,
                    auth: #auth_tokens,
                    read: |this: &#entity, ctx: &::graphql_orm::async_graphql::Context<'_>| {
                        let _ = ctx;
                        #read_this
                    },
                }
            }
        });

        return quote! {
            #[allow(clippy::all, clippy::pedantic)]
            impl ::graphql_orm::__private::scalar_object::GeneratedContextScalarObjectFields for #entity {
                const FIELDS: &'static [::graphql_orm::__private::scalar_object::ContextScalarObjectField<Self>] = &[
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
                    ::graphql_orm::__private::scalar_object::resolve_context_scalar_object::<#backend, Self>(
                        self,
                        ctx,
                        <Self as ::graphql_orm::__private::scalar_object::GeneratedContextScalarObjectFields>::FIELDS,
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
                    ::graphql_orm::__private::scalar_object::create_context_scalar_type_info::<Self>(
                        registry,
                        #type_name,
                        ::std::option::Option::Some(#description),
                        <Self as ::graphql_orm::__private::scalar_object::GeneratedContextScalarObjectFields>::FIELDS,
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
        };
    }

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
        let auth_tokens = match auth {
            FieldAuth::Field(policy) => quote! {
                ::graphql_orm::graphql::wrapper_object::ScalarFieldAuth::Field(#policy)
            },
            FieldAuth::NodeId { entity, disclosed } => quote! {
                ::graphql_orm::graphql::wrapper_object::ScalarFieldAuth::NodeId {
                    entity: #entity,
                    disclosed: &[#(#disclosed),*],
                }
            },
            FieldAuth::DerivedScalar { .. } => {
                unreachable!("derived_scalar fields use the context-aware scalar table")
            }
        };
        quote! {
            ::graphql_orm::graphql::wrapper_object::ScalarObjectField {
                name: #name,
                description: ::std::option::Option::Some(#description),
                type_info: <#output_type as ::graphql_orm::async_graphql::OutputType>::create_type_info,
                auth: #auth_tokens,
                read: |this: &#entity| { #read_this },
            }
        }
    });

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
