//! Shared parsing, exposure, chunking, and token-emission helpers for
//! `schema_roots!` and `compose_schema_roots!`.

use std::collections::BTreeSet;

use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::{Ident, Token};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GeneratedRootExposure {
    All,
    None,
    Allowlist,
    Denylist,
}

impl GeneratedRootExposure {
    pub(super) fn parse(label: &str, lit: syn::LitStr) -> syn::Result<Self> {
        let span = lit.span();
        match lit.value().as_str() {
            "all" => Ok(Self::All),
            "none" => Ok(Self::None),
            "allowlist" => Ok(Self::Allowlist),
            "denylist" => Ok(Self::Denylist),
            _ => Err(syn::Error::new(
                span,
                format!("{label} must be one of \"all\", \"none\", \"allowlist\", or \"denylist\""),
            )),
        }
    }
}

pub(super) fn parse_ident_list(content: ParseStream) -> syn::Result<Vec<Ident>> {
    let list = Punctuated::<Ident, Token![,]>::parse_terminated(content)?;
    Ok(list.into_iter().collect())
}

pub(super) fn reject_duplicate<T>(value: &Option<T>, label: &Ident) -> syn::Result<()> {
    if value.is_some() {
        return Err(syn::Error::new(
            label.span(),
            format!("duplicate `{}`", label),
        ));
    }
    Ok(())
}

pub(super) fn parse_max_page_limit(input: ParseStream) -> syn::Result<u32> {
    let lit: syn::LitInt = input.parse()?;
    let maximum = lit.base10_parse::<u32>()?;
    if maximum == 0 || i32::try_from(maximum).is_err() {
        return Err(syn::Error::new(
            lit.span(),
            "`max_page_limit` must be a positive integer that fits a GraphQL Int",
        ));
    }
    Ok(maximum)
}

pub(super) fn schema_policy_value_tokens(
    policy: &str,
    span: proc_macro2::Span,
) -> syn::Result<TokenStream> {
    match policy {
        "external_read_only" => {
            Ok(quote! { ::graphql_orm::graphql::orm::SchemaPolicy::ExternalReadOnly })
        }
        "external_writable" => {
            Ok(quote! { ::graphql_orm::graphql::orm::SchemaPolicy::ExternalWritable })
        }
        "validate_only" => Ok(quote! { ::graphql_orm::graphql::orm::SchemaPolicy::ValidateOnly }),
        "plan_only" => Ok(quote! { ::graphql_orm::graphql::orm::SchemaPolicy::PlanOnly }),
        "managed" => Ok(quote! { ::graphql_orm::graphql::orm::SchemaPolicy::Managed }),
        other => Err(syn::Error::new(
            span,
            format!("unexpected schema_policy variant `{other}`"),
        )),
    }
}

pub(super) fn is_generated_exposed(
    mode: GeneratedRootExposure,
    entity: &Ident,
    allowlist: &BTreeSet<String>,
    denylist: &BTreeSet<String>,
) -> bool {
    match mode {
        GeneratedRootExposure::All => true,
        GeneratedRootExposure::None => false,
        GeneratedRootExposure::Allowlist => allowlist.contains(&entity.to_string()),
        GeneratedRootExposure::Denylist => !denylist.contains(&entity.to_string()),
    }
}

pub(super) fn async_graphql_merged_object_derive() -> TokenStream {
    quote! { ::graphql_orm::async_graphql::MergedObject }
}

pub(super) fn emit_chunked_merged(
    name: &str,
    custom_ops: Option<&[TokenStream]>,
    types: &[TokenStream],
    derive_macro: TokenStream,
) -> TokenStream {
    const CHUNK_SIZE: usize = 12;
    let span = proc_macro2::Span::mixed_site();
    let mut chunk_defs = Vec::new();
    let mut root_chunk_idents = Vec::new();

    // Custom operation root chunks (Query, Mutation, and Subscription)
    if let Some(ops) = custom_ops
        && !ops.is_empty()
    {
        if ops.len() <= CHUNK_SIZE {
            let chunk_name = syn::Ident::new(&format!("{}RootCustomOpsChunk", name), span);
            chunk_defs.push(quote! {
                #[derive(#derive_macro, Default)]
                pub struct #chunk_name(
                    #(#ops),*
                );
            });
            root_chunk_idents.push(chunk_name);
        } else {
            for (i, chunk_ops) in ops.chunks(CHUNK_SIZE).enumerate() {
                let chunk_name = syn::Ident::new(&format!("{}RootCustomOpsChunk{}", name, i), span);
                chunk_defs.push(quote! {
                    #[derive(#derive_macro, Default)]
                    pub struct #chunk_name(
                        #(#chunk_ops),*
                    );
                });
                root_chunk_idents.push(chunk_name);
            }
        }
    }

    // Entity type chunks
    for (i, chunk_types) in types.chunks(CHUNK_SIZE).enumerate() {
        let chunk_name = syn::Ident::new(&format!("{}RootChunk{}", name, i), span);
        chunk_defs.push(quote! {
            #[derive(#derive_macro, Default)]
            pub struct #chunk_name(
                #(#chunk_types),*
            );
        });
        root_chunk_idents.push(chunk_name);
    }

    // Group chunks hierarchically when more than CHUNK_SIZE chunks exist so
    // no MergedObject/MergedSubscription tuple ever exceeds CHUNK_SIZE fields.
    let mut level = 0usize;
    while root_chunk_idents.len() > CHUNK_SIZE {
        let mut next_level = Vec::new();
        for (i, group) in root_chunk_idents.chunks(CHUNK_SIZE).enumerate() {
            let group_name = syn::Ident::new(&format!("{}RootGroup{}_{}", name, level, i), span);
            chunk_defs.push(quote! {
                #[derive(#derive_macro, Default)]
                pub struct #group_name(
                    #(#group),*
                );
            });
            next_level.push(group_name);
        }
        root_chunk_idents = next_level;
        level += 1;
    }

    let root_name = syn::Ident::new(&format!("{}Root", name), span);
    let graphql_name = name;
    quote! {
        #(#chunk_defs)*
        #[derive(#derive_macro, Default)]
        #[graphql(name = #graphql_name)]
        pub struct #root_name(
            #(#root_chunk_idents),*
        );
    }
}

// Keep the emitted tuple structs intact. Rust evaluates the contributing
// entities' associated constants, including for derives in other crates. The
// schema uses the original struct when any field remains, or async-graphql's
// empty root when the derives removed every generated field.
pub(super) fn select_schema_root(
    name: &str,
    empty: TokenStream,
    sources: &[TokenStream],
    opt_outs: &[TokenStream],
    has_custom_ops: bool,
) -> (TokenStream, TokenStream) {
    let root = quote::format_ident!("{name}Root", span = proc_macro2::Span::mixed_site());
    if has_custom_ops || sources.is_empty() {
        return (quote! {}, quote! { #root });
    }

    let selected = quote::format_ident!(
        "__GomSchema{name}Root",
        span = proc_macro2::Span::mixed_site()
    );
    let definition = quote! {
        type #selected = <::graphql_orm::graphql::orm::GeneratedRootSelection<
            {
                !(#(#opt_outs)||*)
                    || ::graphql_orm::graphql::orm::has_generated_root_fields(&[#(#sources),*])
            },
        > as ::graphql_orm::graphql::orm::SelectGeneratedRoot<#root, #empty>>::Root;
    };
    (definition, quote! { #selected })
}

pub(super) fn root_field_source_tokens(entity: &Ident, constant: &str) -> TokenStream {
    let constant = syn::Ident::new(constant, proc_macro2::Span::mixed_site());
    quote! {
        ::graphql_orm::graphql::orm::RootFieldSource {
            owner: stringify!(#entity),
            fields: #entity::#constant,
        }
    }
}

pub(super) fn handwritten_root_field_source_tokens(root: &TokenStream) -> TokenStream {
    quote! {
        ::graphql_orm::graphql::orm::RootFieldSource {
            owner: stringify!(#root),
            fields: <#root as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>
                ::ROOT_FIELD_NAMES,
        }
    }
}

pub(super) fn operation_metadata_group_tokens(
    entity: &Ident,
    mutations_exposed: bool,
    subscriptions_exposed: bool,
) -> TokenStream {
    quote! {
        (
            <#entity as ::graphql_orm::graphql::orm::GraphqlOperationMetadata>
                ::generated_graphql_operations(),
            #mutations_exposed,
            #subscriptions_exposed,
        )
    }
}

pub(super) fn semantic_entity_source_tokens(entity: &Ident) -> TokenStream {
    quote! {
        ::graphql_orm::graphql::orm::GraphqlSemanticEntitySource::of::<#entity>(
            <#entity as ::graphql_orm::graphql::orm::Entity>
                ::graphql_semantic_metadata()
                .expect("GraphQLEntity must emit semantic metadata"),
        )
    }
}

pub(super) fn semantic_type_source_tokens(semantic_type: &Ident) -> TokenStream {
    quote! {
        ::graphql_orm::graphql::orm::GraphqlSemanticEntitySource::of::<#semantic_type>(
            <#semantic_type as ::graphql_orm::graphql::orm::GraphqlSemanticObjectMetadata>
                ::graphql_semantic_object(),
        )
    }
}

pub(super) fn semantic_custom_operation_tokens(root: &Ident) -> TokenStream {
    quote! {
        <#root as ::graphql_orm::graphql::orm::GraphqlCustomOperationMetadata>
            ::graphql_custom_operations()
            .iter()
            .cloned()
    }
}

pub(super) fn described_result_type_tokens(root: &Ident) -> TokenStream {
    quote! {
        <#root as ::graphql_orm::graphql::orm::GraphqlCustomOperationMetadata>
            ::graphql_custom_result_type_sources()
    }
}

pub(super) fn interpretation_entity_tokens(
    entity: &Ident,
    backend_marker: &TokenStream,
) -> TokenStream {
    quote! {
        ::graphql_orm::graphql::orm::InterpretationEntity::of::<#entity, #backend_marker>(
            #entity::__GOM_INTERPRETATION_SOURCE,
        ).with_changed_replay(#entity::__GOM_CHANGED_REPLAY)
    }
}

pub(super) fn client_entity_source_tokens(
    entity: &Ident,
    backend_marker: &TokenStream,
) -> TokenStream {
    quote! {
        ::graphql_orm::graphql::orm::ClientEntitySource::of::<#entity, #backend_marker>(
            #entity::__GOM_CHANGED_ROOT_NAME,
            #entity::__GOM_CHANGED_STARTED_SIGNAL,
        ).with_changed_replay(#entity::__GOM_CHANGED_REPLAY)
    }
}

pub(super) fn resolver_entity_source_tokens(entity: &Ident) -> TokenStream {
    quote! {
        ::graphql_orm::graphql::orm::ResolverEntitySource::of::<#entity>(
            #entity::__GOM_RESOLVER_FACTS,
            {
                #[allow(dead_code)]
                trait OutputFallback {
                    fn __gom_mounted_relation_fields() -> &'static [&'static str] { &[] }
                }
                impl<T> OutputFallback for T {}
                #entity::__gom_mounted_relation_fields()
            },
        )
    }
}

pub(super) fn schema_loader_tokens(
    entity: &Ident,
    backend_marker: &TokenStream,
    database_expr: &TokenStream,
) -> TokenStream {
    quote! {
        let builder = builder.data(
            ::graphql_orm::async_graphql::dataloader::DataLoader::new(
                ::graphql_orm::graphql::loaders::RelationLoader::<#entity, #backend_marker>::__generated(#database_expr.clone()),
                ::graphql_orm::tokio::spawn,
            )
        );
        // Federation entity resolvers batch their representations here.
        // The loader is registered for every entity so that adding a
        // key never changes the schema wiring.
        let builder = builder.data(
            ::graphql_orm::async_graphql::dataloader::DataLoader::new(
                ::graphql_orm::graphql::loaders::FederationKeyLoader::<#entity, #backend_marker>::new(#database_expr.clone()),
                ::graphql_orm::tokio::spawn,
            )
        );
    }
}
