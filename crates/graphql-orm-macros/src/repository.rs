use std::collections::{BTreeSet, HashSet};

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::visit_mut::{self, VisitMut};
use syn::{DeriveInput, Fields, Item, ItemStruct, parse_quote};

use crate::backend::BackendKind;
use crate::backend::{backend_marker_tokens, resolve_backend};
use crate::entity::{has_graphql_entity_attribute, parse_entity_metadata, parse_field_metadata};
use crate::naming::graphql_field_name;

pub(crate) fn ensure_repository_declaration(input: &DeriveInput) -> syn::Result<()> {
    if has_graphql_entity_attribute(&input.attrs) {
        return Err(syn::Error::new_spanned(
            input,
            "RepositoryEntity requires #[repository_entity(...)], not #[graphql_entity(...)]",
        ));
    }
    if !input
        .attrs
        .iter()
        .any(|attribute| attribute.path().is_ident("repository_entity"))
    {
        return Err(syn::Error::new_spanned(
            input,
            "RepositoryEntity requires #[repository_entity(...)]",
        ));
    }
    let metadata = parse_entity_metadata(&input.attrs)?;
    if metadata.schema_only {
        return Err(syn::Error::new_spanned(
            input,
            "RepositoryEntity cannot use schema_only; use GraphQLSchemaEntity for metadata-only declarations",
        ));
    }
    if metadata.auth.is_some() {
        return Err(syn::Error::new_spanned(
            input,
            "repository-only entities do not generate GraphQL resolvers and cannot declare resolver auth; use read_policy/write_policy and repository authorization",
        ));
    }
    let backend = resolve_backend(
        metadata.backend.as_ref(),
        input.ident.span(),
        "repository_entity",
    )?;
    if backend == BackendKind::Mssql
        && metadata.schema_policy.as_deref() != Some("external_writable")
        && (metadata.upsert.is_some()
            || metadata.repository_mutations
            || metadata.append_only
            || metadata.retention_policy.is_some()
            || metadata.notify_handler.is_some())
    {
        return Err(syn::Error::new_spanned(
            input,
            "repository-only MSSQL writes require schema_policy = \"external_writable\"; retention remains unsupported",
        ));
    }
    Ok(())
}

pub(crate) fn strip_entity_graphql_surface(
    input: &DeriveInput,
    tokens: TokenStream,
) -> syn::Result<TokenStream> {
    let entity_name = input.ident.to_string();
    let where_name = format!("{entity_name}WhereInput");
    let order_name = format!("{entity_name}OrderByInput");
    let sensitive = sensitive_fields(input)?;
    let mut file = syn::parse2::<syn::File>(tokens)?;
    let mut debug_impls = Vec::new();
    let (create_authorizer, update_authorizer) = repository_write_authorizers(input)?;

    file.items.retain_mut(|item| match item {
        Item::Impl(item_impl)
            if has_async_graphql_impl_attribute(&item_impl.attrs)
                || is_async_graphql_output_impl(item_impl) =>
        {
            false
        }
        Item::Struct(item_struct) if item_struct.ident == where_name => {
            sanitize_plain_struct(item_struct, true, true);
            debug_impls.push(debug_impl(item_struct, &sensitive));
            true
        }
        Item::Struct(item_struct) if item_struct.ident == order_name => {
            sanitize_plain_struct(item_struct, true, false);
            true
        }
        Item::Impl(item_impl)
            if item_impl
                .trait_
                .as_ref()
                .and_then(|(_, path, _)| path.segments.last())
                .is_some_and(|segment| segment.ident == "Entity") =>
        {
            if let Some(authorizer) = create_authorizer.clone() {
                item_impl.items.push(authorizer);
            }
            if let Some(authorizer) = update_authorizer.clone() {
                item_impl.items.push(authorizer);
            }
            true
        }
        _ => true,
    });
    file.items.extend(debug_impls);
    let output = file.into_token_stream();
    if contains_generated_graphql_impl(&output) {
        return Err(syn::Error::new_spanned(
            input,
            "internal RepositoryEntity generation error: an async-graphql implementation remained in emitted entity code",
        ));
    }
    Ok(output)
}

struct RepositorySensitiveEventRedactor<'a> {
    changed_event: syn::Ident,
    fields: &'a BTreeSet<String>,
    redact_identity: bool,
}

impl VisitMut for RepositorySensitiveEventRedactor<'_> {
    fn visit_item_struct_mut(&mut self, item: &mut ItemStruct) {
        if item.ident == self.changed_event
            && let Fields::Named(fields) = &mut item.fields
        {
            fields.named = std::mem::take(&mut fields.named)
                .into_iter()
                .filter(|field| {
                    field.ident.as_ref().is_none_or(|ident| {
                        ident != "entity"
                            && (!self.redact_identity || (ident != "id" && ident != "key"))
                    })
                })
                .collect();
        }
        visit_mut::visit_item_struct_mut(self, item);
    }

    fn visit_impl_item_fn_mut(&mut self, function: &mut syn::ImplItemFn) {
        if function.sig.ident == "__gom_capture_entity_state" {
            let sensitive = self.fields.iter().collect::<Vec<_>>();
            function.block = parse_quote!({
                ::graphql_orm::graphql::orm::entity_state_redacted(
                    entity,
                    &[#(#sensitive),*],
                )
            });
        } else if function.sig.ident == "__gom_hook_event_id" && self.redact_identity {
            function.block = parse_quote!({ "[redacted]".to_string() });
        }
        visit_mut::visit_impl_item_fn_mut(self, function);
    }

    fn visit_expr_struct_mut(&mut self, expression: &mut syn::ExprStruct) {
        let type_name = expression
            .path
            .segments
            .last()
            .map(|segment| &segment.ident);
        if type_name == Some(&self.changed_event) {
            expression.fields = std::mem::take(&mut expression.fields)
                .into_iter()
                .filter(|field| {
                    !matches!(&field.member, syn::Member::Named(ident)
                        if ident == "entity"
                            || (self.redact_identity && (ident == "id" || ident == "key")))
                })
                .collect();
        } else if type_name.is_some_and(|ident| ident == "MutationEvent") && self.redact_identity {
            for field in &mut expression.fields {
                if matches!(&field.member, syn::Member::Named(ident) if ident == "id") {
                    field.expr = parse_quote!("[redacted]".to_string());
                }
            }
        } else if type_name.is_some_and(|ident| ident == "MutationFieldValue") {
            let sensitive = expression.fields.iter().any(|field| {
                if !matches!(&field.member, syn::Member::Named(ident) if ident == "field") {
                    return false;
                }
                let syn::Expr::Lit(literal) = &field.expr else {
                    return false;
                };
                let syn::Lit::Str(value) = &literal.lit else {
                    return false;
                };
                self.fields.contains(&value.value())
            });
            if sensitive {
                for field in &mut expression.fields {
                    if matches!(&field.member, syn::Member::Named(ident) if ident == "value") {
                        field.expr = parse_quote!(::graphql_orm::graphql::orm::SqlValue::String(
                            "[redacted]".to_string()
                        ));
                    }
                }
            }
        }
        visit_mut::visit_expr_struct_mut(self, expression);
    }
}

fn repository_write_authorizers(
    input: &DeriveInput,
) -> syn::Result<(Option<syn::ImplItem>, Option<syn::ImplItem>)> {
    let metadata = parse_entity_metadata(&input.attrs)?;
    let backend = resolve_backend(
        metadata.backend.as_ref(),
        input.ident.span(),
        "repository_entity",
    )?;
    let writable_backend = (backend != BackendKind::Mssql
        || metadata.schema_policy.as_deref() == Some("external_writable"))
        && metadata.schema_policy.as_deref() != Some("external_read_only");
    let syn::Data::Struct(data) = &input.data else {
        return Ok((None, None));
    };
    let Fields::Named(fields) = &data.fields else {
        return Ok((None, None));
    };
    let primary_keys = fields
        .named
        .iter()
        .filter(|field| parse_field_metadata(field).is_ok_and(|meta| meta.is_primary_key))
        .collect::<Vec<_>>();
    let composite = primary_keys.len() > 1;
    let create_available = writable_backend && (!composite || metadata.repository_mutations);
    let update_available = create_available && !metadata.append_only;
    if !create_available {
        return Ok((None, None));
    }
    let first_primary = primary_keys.first().copied().or_else(|| {
        fields
            .named
            .iter()
            .find(|field| field.ident.as_ref().is_some_and(|ident| ident == "id"))
    });
    let auto_generated_pk = first_primary
        .and_then(|field| {
            parse_field_metadata(field).ok().map(|meta| {
                meta.auto_generated
                    .unwrap_or_else(|| field.ident.as_ref().is_some_and(|ident| ident == "id"))
            })
        })
        .unwrap_or(false);
    let entity = &input.ident;
    let create_input = syn::Ident::new(&format!("Create{entity}Input"), entity.span());
    let update_input = syn::Ident::new(&format!("Update{entity}Input"), entity.span());
    let graphql_rename_fields = metadata.graphql_rename_fields.as_deref();
    let serde_rename_all = metadata.serde_rename_all.as_deref();
    let entity_name = entity.to_string();
    let mut create_checks = Vec::new();
    let mut update_checks = Vec::new();
    for field in &fields.named {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        let field_meta = parse_field_metadata(field)?;
        if field_meta.is_relation || field_meta.skip_db {
            continue;
        }
        let rust_name = ident.to_string();
        let api_name = graphql_field_name(
            &field_meta,
            &rust_name,
            graphql_rename_fields,
            serde_rename_all,
        );
        let policy = field_meta
            .write_policy
            .as_deref()
            .map(|policy| quote! { ::core::option::Option::Some(#policy) })
            .unwrap_or_else(|| quote! { ::core::option::Option::None });
        let timestamp = field_meta.timestamp_behavior(&rust_name).exclude_input;
        let include_create =
            (!field_meta.is_primary_key || !auto_generated_pk) && !timestamp && field_meta.write;
        if include_create {
            create_checks.push(quote! {
                db.ensure_repository_writable_field(
                    ::core::option::Option::None,
                    #entity_name,
                    #api_name,
                    #policy,
                    ::core::option::Option::None,
                    ::core::option::Option::Some(&input.#ident as &(dyn ::std::any::Any + Send + Sync)),
                ).await.map_err(::graphql_orm::graphql::errors::sqlx_error_from_public)?;
            });
        }
        if !field_meta.is_primary_key && !timestamp && field_meta.write {
            update_checks.push(quote! {
                if let ::core::option::Option::Some(value) = input.#ident.as_ref() {
                    db.ensure_repository_writable_field(
                        ::core::option::Option::None,
                        #entity_name,
                        #api_name,
                        #policy,
                        existing,
                        ::core::option::Option::Some(value as &(dyn ::std::any::Any + Send + Sync)),
                    ).await.map_err(::graphql_orm::graphql::errors::sqlx_error_from_public)?;
                }
            });
        }
    }
    let create_authorizer = parse_quote! {
        fn authorize_repository_create_fields<'a, B: ::graphql_orm::graphql::orm::OrmBackend>(
            db: &'a ::graphql_orm::db::Database<B>,
            input: &'a (dyn ::std::any::Any + Send + Sync),
        ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
            ::std::boxed::Box::pin(async move {
                let input = input.downcast_ref::<#create_input>().ok_or_else(|| {
                    ::graphql_orm::sqlx::Error::Protocol(
                        concat!("repository create input type mismatch for ", stringify!(#entity)).to_string()
                    )
                })?;
                #(#create_checks)*
                ::core::result::Result::Ok(())
            })
        }
    };
    let update_authorizer = update_available.then(|| parse_quote! {
        fn authorize_repository_update_fields<'a, B: ::graphql_orm::graphql::orm::OrmBackend>(
            db: &'a ::graphql_orm::db::Database<B>,
            existing: ::core::option::Option<&'a (dyn ::std::any::Any + Send + Sync)>,
            input: &'a (dyn ::std::any::Any + Send + Sync),
        ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
            ::std::boxed::Box::pin(async move {
                let input = input.downcast_ref::<#update_input>().ok_or_else(|| {
                    ::graphql_orm::sqlx::Error::Protocol(
                        concat!("repository update input type mismatch for ", stringify!(#entity)).to_string()
                    )
                })?;
                #(#update_checks)*
                ::core::result::Result::Ok(())
            })
        }
    });
    Ok((Some(create_authorizer), update_authorizer))
}

pub(crate) fn strip_operations_graphql_surface(
    input: &DeriveInput,
    tokens: TokenStream,
) -> syn::Result<TokenStream> {
    let entity_name = input.ident.to_string();
    let metadata = parse_entity_metadata(&input.attrs)?;
    let plural_name = metadata
        .plural_name
        .as_ref()
        .map(syn::LitStr::value)
        .unwrap_or_else(|| format!("{entity_name}s"));
    let removed = HashSet::from([
        format!("{entity_name}Edge"),
        format!("{entity_name}Connection"),
        format!("{entity_name}AuthorizedScanPage"),
        format!("{entity_name}SearchEdge"),
        format!("{entity_name}SearchConnection"),
        format!("GraphQLCreate{entity_name}Input"),
        format!("GraphQLUpdate{entity_name}Input"),
        format!("{entity_name}Result"),
        format!("Upsert{entity_name}Result"),
        format!("{entity_name}Queries"),
        format!("{entity_name}Mutations"),
        format!("{entity_name}Subscriptions"),
        format!("Update{plural_name}Result"),
        format!("Delete{plural_name}Result"),
    ]);
    let create_name = format!("Create{entity_name}Input");
    let update_name = format!("Update{entity_name}Input");
    let keyset_order_name = format!("{entity_name}KeysetOrderByInput");
    let key_name = format!("{entity_name}Key");
    let changed_event_name = format!("{entity_name}ChangedEvent");
    let sensitive = sensitive_fields(input)?;
    let backend = resolve_backend(
        metadata.backend.as_ref(),
        input.ident.span(),
        "repository_entity",
    )?;
    let backend_marker = backend_marker_tokens(backend);
    let entity_ident = &input.ident;
    let where_ident = syn::Ident::new(&format!("{entity_name}WhereInput"), input.ident.span());
    let order_ident = syn::Ident::new(&format!("{entity_name}OrderByInput"), input.ident.span());
    let mut file = syn::parse2::<syn::File>(tokens)?;
    if !sensitive.is_empty() {
        RepositorySensitiveEventRedactor {
            changed_event: syn::Ident::new(&changed_event_name, input.ident.span()),
            fields: &sensitive,
            redact_identity: has_sensitive_primary_key(input)?,
        }
        .visit_file_mut(&mut file);
    }
    let mut debug_impls = Vec::new();

    file.items.retain_mut(|item| match item {
        Item::Struct(item_struct) if removed.contains(&item_struct.ident.to_string()) => false,
        Item::Struct(item_struct) if item_struct.ident == changed_event_name => {
            sanitize_plain_struct(item_struct, false, false);
            true
        }
        Item::Struct(item_struct) if item_struct.ident == keyset_order_name => {
            sanitize_plain_struct(item_struct, true, false);
            true
        }
        Item::Struct(item_struct)
            if item_struct.ident == create_name
                || item_struct.ident == update_name
                || item_struct.ident == key_name =>
        {
            let default = item_struct.ident == update_name;
            sanitize_plain_struct(item_struct, default, true);
            debug_impls.push(debug_impl(item_struct, &sensitive));
            true
        }
        Item::Impl(item_impl) if has_async_graphql_impl_attribute(&item_impl.attrs) => false,
        // Hand-emitted wrapper object output (the retained ChangedEvent's).
        Item::Impl(item_impl)
            if is_async_graphql_output_impl(item_impl) || is_graphql_getter_impl(item_impl) =>
        {
            false
        }
        Item::Impl(item_impl)
            if token_stream_mentions_any(&item_impl.to_token_stream(), &removed) =>
        {
            false
        }
        Item::Impl(item_impl)
            if impl_self_ident(item_impl).is_some_and(|ident| ident == entity_name) =>
        {
            remove_pool_bound_public_methods(item_impl);
            true
        }
        _ => true,
    });
    file.items.extend(debug_impls);
    file.items.push(parse_quote! {
        impl #entity_ident {
            /// Start a bounded, policy-aware repository query without exposing a raw pool.
            pub fn query(
                db: &::graphql_orm::db::Database<#backend_marker>,
            ) -> ::graphql_orm::graphql::orm::RepositoryQuery<'_, Self, #where_ident, #order_ident, #backend_marker> {
                ::graphql_orm::graphql::orm::RepositoryQuery::new(db)
            }
        }
    });
    file.items.push(parse_quote! {
        impl ::graphql_orm::graphql::orm::GraphqlOperationMetadata for #entity_ident {
            fn generated_graphql_operations(
            ) -> &'static [::graphql_orm::graphql::orm::GeneratedGraphqlOperationDescriptor] {
                &[]
            }
        }
    });
    let output = file.into_token_stream();
    if contains_generated_graphql_impl(&output) {
        return Err(syn::Error::new_spanned(
            input,
            "internal RepositoryEntity generation error: an async-graphql implementation remained in emitted repository code",
        ));
    }
    Ok(output)
}

fn impl_self_ident(item: &syn::ItemImpl) -> Option<String> {
    let syn::Type::Path(path) = item.self_ty.as_ref() else {
        return None;
    };
    path.path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
}

fn remove_pool_bound_public_methods(item: &mut syn::ItemImpl) {
    item.items.retain_mut(|member| {
        let syn::ImplItem::Fn(function) = member else {
            return true;
        };
        if !matches!(function.vis, syn::Visibility::Public(_)) {
            return true;
        }
        let pool_bound = function.sig.inputs.iter().any(|argument| {
            let syn::FnArg::Typed(argument) = argument else {
                return false;
            };
            matches!(argument.pat.as_ref(), syn::Pat::Ident(ident) if ident.ident == "pool")
        });
        if pool_bound {
            return false;
        }

        // Repository-only entities route list reads through the Database-bound,
        // policy-aware query builder. The GraphQL generator's compatibility
        // helpers otherwise call EntityQuery directly and would not enforce the
        // repository row/field policy boundary.
        if function.sig.ident == "find_all" {
            function.block = parse_quote!({ Self::query(db).fetch_all().await });
        } else if function.sig.ident == "find_many" {
            function.block =
                parse_quote!({ Self::query(db).filter(where_input).fetch_all().await });
        }
        true
    });
}

fn sensitive_fields(input: &DeriveInput) -> syn::Result<BTreeSet<String>> {
    let entity_metadata = parse_entity_metadata(&input.attrs)?;
    let syn::Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            input,
            "RepositoryEntity can only be derived for structs",
        ));
    };
    let Fields::Named(fields) = &data.fields else {
        return Err(syn::Error::new_spanned(
            input,
            "RepositoryEntity requires named fields",
        ));
    };
    let mut sensitive = BTreeSet::new();
    for field in &fields.named {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        let metadata = parse_field_metadata(field)?;
        if !metadata.sensitive {
            continue;
        }
        let rust_name = ident.to_string();
        sensitive.insert(rust_name.clone());
        sensitive.insert(graphql_field_name(
            &metadata,
            &rust_name,
            entity_metadata.graphql_rename_fields.as_deref(),
            entity_metadata.serde_rename_all.as_deref(),
        ));
        if let Some(column) = metadata.db_column {
            sensitive.insert(column);
        }
    }
    Ok(sensitive)
}

fn has_sensitive_primary_key(input: &DeriveInput) -> syn::Result<bool> {
    let syn::Data::Struct(data) = &input.data else {
        return Ok(false);
    };
    for field in &data.fields {
        let metadata = parse_field_metadata(field)?;
        if metadata.is_primary_key && metadata.sensitive {
            return Ok(true);
        }
    }
    Ok(false)
}

fn sanitize_plain_struct(item: &mut ItemStruct, default: bool, manual_debug: bool) {
    item.attrs.retain(|attribute| {
        let path = attribute.path();
        !path.is_ident("derive") && !path.is_ident("graphql") && !path.is_ident("serde")
    });
    item.attrs.push(if default {
        if manual_debug {
            parse_quote!(#[derive(Clone, Default)])
        } else {
            parse_quote!(#[derive(Clone, Debug, Default)])
        }
    } else {
        parse_quote!(#[derive(Clone)])
    });
    if let Fields::Named(fields) = &mut item.fields {
        for field in &mut fields.named {
            field
                .attrs
                .retain(|attribute| !attribute.path().is_ident("graphql"));
        }
    }
}

fn debug_impl(item: &ItemStruct, sensitive: &BTreeSet<String>) -> Item {
    let ident = &item.ident;
    let name = ident.to_string();
    let fields = match &item.fields {
        Fields::Named(fields) => fields
            .named
            .iter()
            .filter_map(|field| field.ident.as_ref())
            .map(|field| {
                let label = field.to_string();
                if sensitive.contains(&label) {
                    quote! { debug.field(#label, &"[redacted]"); }
                } else {
                    quote! { debug.field(#label, &self.#field); }
                }
            })
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    parse_quote! {
        impl ::std::fmt::Debug for #ident {
            fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                let mut debug = formatter.debug_struct(#name);
                #(#fields)*
                debug.finish()
            }
        }
    }
}

fn has_async_graphql_impl_attribute(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        let path = attribute.path();
        path.segments.iter().any(|segment| {
            matches!(
                segment.ident.to_string().as_str(),
                "Object" | "Subscription" | "ComplexObject"
            )
        }) && path
            .segments
            .iter()
            .any(|segment| segment.ident == "async_graphql")
    })
}

/// An `async_graphql` or hand-emitted GraphQL trait impl (output, input, or enum).
fn is_async_graphql_output_impl(item: &syn::ItemImpl) -> bool {
    let Some((_, path, _)) = item.trait_.as_ref() else {
        return false;
    };
    if path
        .segments
        .iter()
        .any(|segment| segment.ident == "async_graphql")
        && path.segments.last().is_some_and(|segment| {
            matches!(
                segment.ident.to_string().as_str(),
                "OutputType"
                    | "ContainerType"
                    | "ObjectType"
                    | "InputType"
                    | "InputObjectType"
                    | "EnumType"
            )
        })
    {
        return true;
    }
    if path
        .segments
        .iter()
        .any(|segment| segment.ident == "wrapper_object")
        && path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "GeneratedScalarObjectFields")
    {
        return true;
    }
    if path
        .segments
        .iter()
        .any(|segment| segment.ident == "input_object")
        && path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "GeneratedInputFields")
    {
        return true;
    }
    // Hand-emitted enums also emit `impl From<Enum> for async_graphql::Value`.
    if path
        .segments
        .last()
        .is_some_and(|segment| segment.ident == "From")
    {
        let self_ty = item.self_ty.to_token_stream().to_string();
        if self_ty.contains("async_graphql") && self_ty.contains("Value") {
            return true;
        }
    }
    false
}

/// An inherent impl of GraphQL field getters only: every item is an
/// `async fn` that takes an `async_graphql` context.
fn is_graphql_getter_impl(item: &syn::ItemImpl) -> bool {
    item.trait_.is_none()
        && !item.items.is_empty()
        && item.items.iter().all(|item| {
            let syn::ImplItem::Fn(function) = item else {
                return false;
            };
            function.sig.asyncness.is_some()
                && function.sig.inputs.iter().any(|input| {
                    let syn::FnArg::Typed(argument) = input else {
                        return false;
                    };
                    let rendered = argument.ty.to_token_stream().to_string();
                    rendered.contains("async_graphql") && rendered.contains("Context")
                })
        })
}

fn token_stream_mentions_any(tokens: &TokenStream, names: &HashSet<String>) -> bool {
    tokens.clone().into_iter().any(|token| match token {
        proc_macro2::TokenTree::Ident(ident) => names.contains(&ident.to_string()),
        proc_macro2::TokenTree::Group(group) => token_stream_mentions_any(&group.stream(), names),
        _ => false,
    })
}

fn contains_generated_graphql_impl(tokens: &TokenStream) -> bool {
    let rendered = tokens.to_string();
    [
        "async_graphql :: Object",
        "async_graphql :: InputObject",
        "async_graphql :: SimpleObject",
        "async_graphql :: Subscription",
        "async_graphql :: Enum",
        "async_graphql :: OutputType for",
        "async_graphql :: resolver_utils :: ContainerType for",
        "async_graphql :: ObjectType for",
        "async_graphql :: InputType for",
        "async_graphql :: InputObjectType for",
        "async_graphql :: resolver_utils :: EnumType for",
        "input_object ::",
        "wrapper_object ::",
    ]
    .iter()
    .any(|needle| rendered.contains(needle))
}

#[cfg(test)]
mod aggregate_tests {
    use super::*;

    fn entity(composite: bool) -> DeriveInput {
        let backend = if cfg!(feature = "sqlite") {
            "sqlite"
        } else if cfg!(feature = "postgres") {
            "postgres"
        } else {
            "mssql"
        };
        let other_key = composite.then(|| {
            quote! {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                tenant: String,
            }
        });
        syn::parse2(quote! {
            #[repository_entity(backend = #backend, table = "plain_aggregate", plural = "PlainAggregates")]
            struct PlainAggregate {
                #[primary_key]
                #[graphql_orm(auto_generated = false)]
                id: String,
                #other_key
                amount: i64,
                #[graphql_orm(private, sensitive)]
                secret: String,
                #[graphql_orm(read = false)]
                unreadable: String,
            }
        }).expect("valid repository fixture")
    }

    #[test]
    fn repository_aggregate_enum_and_helpers_are_plain_rust() {
        for composite in [false, true] {
            let input = entity(composite);
            let tokens = strip_entity_graphql_surface(
                &input,
                crate::entity::generate_graphql_entity(&input).expect("generate entity"),
            )
            .expect("strip repository surface");
            let file = syn::parse2::<syn::File>(tokens.clone()).expect("generated Rust");
            let aggregate = file
                .items
                .iter()
                .find_map(|item| match item {
                    Item::Enum(item) if item.ident == "PlainAggregateAggregateField" => Some(item),
                    _ => None,
                })
                .expect("aggregate enum remains");
            let names = aggregate
                .variants
                .iter()
                .map(|variant| variant.ident.to_string())
                .collect::<Vec<_>>();
            assert!(names.contains(&"Amount".into()));
            assert!(!names.contains(&"Secret".into()));
            assert!(!names.contains(&"Unreadable".into()));
            assert_eq!(names.contains(&"Tenant".into()), composite);
            assert!(
                !aggregate
                    .attrs
                    .iter()
                    .any(|attr| attr.path().is_ident("graphql"))
            );
            let attrs = aggregate
                .attrs
                .iter()
                .map(ToTokens::to_token_stream)
                .collect::<TokenStream>()
                .to_string();
            assert!(!attrs.contains("async_graphql"), "{attrs}");
            for plain_trait in ["Clone", "Copy", "Debug", "Eq", "Hash", "PartialEq"] {
                assert!(attrs.contains(plain_trait), "{attrs}");
            }
            let rendered = tokens.to_string();
            assert!(rendered.contains("TypedAggregateField"));
            assert!(rendered.contains("GroupedAggregateQuery"));
            assert!(!contains_generated_graphql_impl(&tokens));
        }
    }

    #[test]
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    fn repository_runtime_keyset_order_keeps_plain_input_and_repository_methods() {
        let mut input = entity(false);
        let syn::Meta::List(metadata) = &mut input.attrs[0].meta else {
            panic!("repository fixture has a surface attribute list");
        };
        metadata
            .tokens
            .extend(quote!(, keyset = "amount asc, id asc"));
        let generated = crate::operations::generate_graphql_operations(&input)
            .expect("generate runtime order operations");
        let plain = strip_operations_graphql_surface(&input, generated)
            .expect("strip runtime order GraphQL surface");
        let rendered = plain.to_string();
        assert!(rendered.contains("PlainAggregateKeysetOrderByInput"));
        assert!(rendered.contains("keyset_page_ordered"));
        assert!(!contains_generated_graphql_impl(&plain));
        let file = syn::parse2::<syn::File>(plain).expect("plain generated Rust");
        let input = file
            .items
            .iter()
            .find_map(|item| match item {
                Item::Struct(item) if item.ident == "PlainAggregateKeysetOrderByInput" => {
                    Some(item)
                }
                _ => None,
            })
            .expect("repository input remains");
        assert!(
            input
                .attrs
                .iter()
                .all(|attribute| !attribute.path().is_ident("graphql"))
        );
    }

    #[test]
    fn repository_surface_guard_rejects_a_remaining_graphql_enum() {
        assert!(contains_generated_graphql_impl(&quote! {
            #[derive(::graphql_orm::async_graphql::Enum)]
            enum Accidental { Amount }
        }));
    }

    #[test]
    fn ordinary_graphql_aggregate_enum_keeps_its_graphql_attributes() {
        let mut input = entity(false);
        let backend = if cfg!(feature = "sqlite") {
            "sqlite"
        } else if cfg!(feature = "postgres") {
            "postgres"
        } else {
            "mssql"
        };
        input.attrs = vec![parse_quote!(
            #[graphql_entity(backend = #backend, table = "plain_aggregate", plural = "PlainAggregates")]
        )];
        let tokens =
            crate::entity::generate_graphql_entity(&input).expect("generate GraphQL entity");
        let file = syn::parse2::<syn::File>(tokens).expect("generated Rust");
        let _aggregate = file
            .items
            .iter()
            .find_map(|item| match item {
                Item::Enum(item) if item.ident == "PlainAggregateAggregateField" => Some(item),
                _ => None,
            })
            .expect("aggregate enum");
        let has_enum_type_impl = file.items.iter().any(|item| {
            matches!(
                item,
                Item::Impl(item_impl)
                    if impl_self_ident(item_impl).as_deref() == Some("PlainAggregateAggregateField")
                        && item_impl
                            .trait_
                            .as_ref()
                            .and_then(|(_, path, _)| path.segments.last())
                            .is_some_and(|segment| segment.ident == "EnumType")
            )
        });
        assert!(has_enum_type_impl);
    }
}
