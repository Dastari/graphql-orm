//! Hand-emitted impls for the generated query, mutation and subscription roots (#677).
//!
//! `operations` still writes each root as an `#[async_graphql::Object]` or
//! `#[async_graphql::Subscription]` impl, which is what the operation
//! catalogue and the shape filters read. As the last step of the derive,
//! [`expand_roots`] replaces those attributes with the impls they would have
//! produced: a static field table and thin dispatch per root over
//! `graphql_orm::__private::root_object`. The attribute expansions add nested
//! `async` bodies per field, which are type- and borrow-checked in the host
//! crate once per entity.
//!
//! The resolver methods keep their signatures and bodies, so every
//! authentication, scope, assurance and policy check stays where it was:
//! after argument parsing and inside the resolver.
//!
//! Only the attributes the generators use are accepted. Anything else is a
//! generator bug and fails the expansion rather than losing metadata.

use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::{
    Attribute, Expr, FnArg, GenericArgument, ImplItem, ImplItemFn, Item, ItemImpl, Lit, Meta,
    PathArguments, Token, Type, TypeParamBound,
};

use crate::naming::async_graphql_rename;
use crate::wrapper_object::{optional_str, rustdoc};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootAttrKind {
    Object,
    Subscription,
}

/// Replace `#[async_graphql::Object]` and `#[async_graphql::Subscription]` on
/// every generated root impl.
pub(crate) fn expand_roots(tokens: TokenStream) -> syn::Result<TokenStream> {
    let file: syn::File = syn::parse2(tokens)?;
    let mut output = TokenStream::new();
    for mut item in file.items {
        if let Item::Impl(implementation) = &mut item {
            match take_root_attribute(implementation)? {
                Some(RootAttrKind::Object) => output.extend(expand_object(implementation)?),
                Some(RootAttrKind::Subscription) => {
                    output.extend(expand_subscription(implementation)?)
                }
                None => output.extend(quote! { #item }),
            }
        } else {
            output.extend(quote! { #item });
        }
    }
    Ok(output)
}

/// Remove the bare `#[..::async_graphql::Object]` or `Subscription` attribute,
/// if present.
///
/// Both attributes take arguments, such as a guard for every field, that the
/// emitted impls do not carry, so an argument list is refused.
fn take_root_attribute(implementation: &mut ItemImpl) -> syn::Result<Option<RootAttrKind>> {
    let mut kind = None;
    let mut kept = Vec::with_capacity(implementation.attrs.len());
    for attr in std::mem::take(&mut implementation.attrs) {
        let Some(found) = root_attribute_kind(&attr) else {
            kept.push(attr);
            continue;
        };
        if !matches!(attr.meta, Meta::Path(_)) {
            let message = match found {
                RootAttrKind::Object => "unsupported generated root object attribute",
                RootAttrKind::Subscription => "unsupported generated root subscription attribute",
            };
            return Err(unsupported(&attr, message));
        }
        if kind.is_some_and(|existing| existing != found) {
            return Err(unsupported(
                &attr,
                "unsupported generated root object attribute",
            ));
        }
        kind = Some(found);
    }
    implementation.attrs = kept;
    Ok(kind)
}

fn root_attribute_kind(attr: &Attribute) -> Option<RootAttrKind> {
    let segments = &attr.path().segments;
    if !segments
        .iter()
        .any(|segment| segment.ident == "async_graphql")
    {
        return None;
    }
    let last = &segments.last()?.ident;
    if last == "Object" {
        Some(RootAttrKind::Object)
    } else if last == "Subscription" {
        Some(RootAttrKind::Subscription)
    } else {
        None
    }
}

/// The field table and dispatch arms do not carry a resolver's conditions.
pub(crate) fn refuse_conditional(method: &ImplItemFn) -> syn::Result<()> {
    let arguments = method.sig.inputs.iter().flat_map(|input| match input {
        FnArg::Receiver(receiver) => &receiver.attrs,
        FnArg::Typed(argument) => &argument.attrs,
    });
    for attr in method.attrs.iter().chain(arguments) {
        if attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr") {
            return Err(unsupported(
                attr,
                "unsupported generated root method attribute",
            ));
        }
    }
    Ok(())
}

pub(crate) struct DirectiveCall {
    path: syn::Path,
    args: Punctuated<Expr, Token![,]>,
}

/// A field or argument's `#[graphql(...)]` arguments.
#[derive(Default)]
pub(crate) struct GraphqlArgs {
    pub(crate) name: Option<String>,
    desc: Option<String>,
    secret: bool,
    pub(crate) skip: bool,
    pub(crate) entity: bool,
    hidden: bool,
    /// Read for generated relation fields only; roots refuse it.
    pub(crate) complexity: Option<String>,
    directives: Vec<DirectiveCall>,
    requires_scopes: Vec<String>,
}

pub(crate) struct Argument {
    pub(crate) ident: syn::Ident,
    ty: Type,
    args: GraphqlArgs,
}

impl Argument {
    pub(crate) fn name(&self) -> String {
        self.args.name.clone().unwrap_or_else(|| {
            async_graphql_rename(&self.ident.unraw().to_string(), Some("camelCase"))
        })
    }
}

fn validate_root_impl(implementation: &ItemImpl) -> syn::Result<(Box<Type>, String)> {
    let root = implementation.self_ty.clone();
    let Type::Path(path) = root.as_ref() else {
        return Err(unsupported(&root, "generated roots are plain types"));
    };
    let Some(root_ident) = path.path.get_ident() else {
        return Err(unsupported(&root, "generated roots are plain types"));
    };
    if !implementation.generics.params.is_empty() {
        return Err(unsupported(&root, "generated roots are not generic"));
    }
    if rustdoc(&implementation.attrs)?.is_some() {
        return Err(unsupported(&root, "generated roots have no description"));
    }
    // The attribute macro's default type name: Pascal case of the Rust name.
    let type_name = async_graphql_rename(&root_ident.to_string(), Some("PascalCase"));
    Ok((root, type_name))
}

fn expand_object(implementation: &mut ItemImpl) -> syn::Result<TokenStream> {
    let (root, type_name) = validate_root_impl(implementation)?;

    let mut fields = Vec::new();
    let mut arms = Vec::new();
    let mut entities = Vec::new();
    let mut finders = Vec::new();
    for item in &mut implementation.items {
        let ImplItem::Fn(method) = item else {
            continue;
        };
        refuse_conditional(method)?;
        let args = take_graphql_args(&mut method.attrs)?;
        let arguments = take_arguments(method)?;
        if args.skip {
            continue;
        }
        if method.sig.asyncness.is_none() {
            return Err(unsupported(&method.sig, "generated resolvers are async"));
        }
        let output = result_value_type(method)?;
        if args.entity {
            entities.push(entity_key(&output, &arguments));
            finders.push((arguments.len(), entity_finder(method, &output, &arguments)?));
        } else {
            let name = args
                .name
                .clone()
                .ok_or_else(|| unsupported(&method.sig, "generated root fields are named"))?;
            fields.push(root_field(&name, method, &output, &args, &arguments)?);
            arms.push(dispatch_arm(&name, method, &arguments));
        }
    }
    if fields.is_empty() && entities.is_empty() {
        return Err(syn::Error::new_spanned(
            &root,
            "A GraphQL Object type must define one or more fields.",
        ));
    }
    let find_entity = find_entity_body(finders);

    Ok(quote! {
        #implementation

        #[allow(clippy::all, clippy::pedantic)]
        #[allow(unreachable_patterns, unused_variables)]
        impl ::graphql_orm::__private::root_object::GeneratedRootObject for #root {
            const NAME: &'static ::std::primitive::str = #type_name;
            const FIELDS: &'static [::graphql_orm::__private::root_object::RootField] = &[#(#fields),*];
            const ENTITIES: &'static [::graphql_orm::__private::root_object::RootEntityKey] = &[#(#entities),*];

            // Generate code for the boxed resolvers where a schema polls the
            // root, not eagerly in every crate that declares an entity.
            #[inline]
            fn start<'a>(
                &'a self,
                ctx: &'a ::graphql_orm::async_graphql::Context<'a>,
            ) -> ::graphql_orm::__private::root_object::RootResolution<'a> {
                ::std::result::Result::Ok(::std::option::Option::Some(
                    match ctx.item.node.name.node.as_str() {
                        #(#arms)*
                        _ => return ::std::result::Result::Ok(::std::option::Option::None),
                    },
                ))
            }
        }

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::resolver_utils::ContainerType for #root {
            async fn resolve_field(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
            ) -> ::graphql_orm::async_graphql::ServerResult<
                ::std::option::Option<::graphql_orm::async_graphql::Value>,
            > {
                ::graphql_orm::__private::root_object::resolve_field(self, ctx).await
            }

            async fn find_entity(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                params: &::graphql_orm::async_graphql::Value,
            ) -> ::graphql_orm::async_graphql::ServerResult<
                ::std::option::Option<::graphql_orm::async_graphql::Value>,
            > {
                #find_entity
            }
        }

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::OutputType for #root {
            fn type_name() -> ::std::borrow::Cow<'static, ::std::primitive::str> {
                ::std::borrow::Cow::Borrowed(#type_name)
            }

            fn create_type_info(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::string::String {
                ::graphql_orm::__private::root_object::create_type_info::<Self>(registry)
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

        impl ::graphql_orm::async_graphql::ObjectType for #root {}
    })
}

fn expand_subscription(implementation: &mut ItemImpl) -> syn::Result<TokenStream> {
    let (root, type_name) = validate_root_impl(implementation)?;

    let mut fields = Vec::new();
    let mut arms = Vec::new();
    for item in &mut implementation.items {
        let ImplItem::Fn(method) = item else {
            continue;
        };
        refuse_conditional(method)?;
        let args = take_graphql_args(&mut method.attrs)?;
        let arguments = take_arguments(method)?;
        if args.skip {
            continue;
        }
        if args.entity || !args.requires_scopes.is_empty() {
            return Err(unsupported(
                &method.sig,
                "unsupported generated root subscription attribute",
            ));
        }
        if method.sig.asyncness.is_none() {
            return Err(unsupported(&method.sig, "generated resolvers are async"));
        }
        let stream = result_value_type(method)?;
        let item_ty = stream_item_type(method, &stream)?;
        let name = args
            .name
            .clone()
            .ok_or_else(|| unsupported(&method.sig, "generated root fields are named"))?;
        fields.push(root_field(&name, method, &item_ty, &args, &arguments)?);
        arms.push(subscription_dispatch_arm(
            &name, method, &item_ty, &arguments,
        ));
    }
    if fields.is_empty() {
        return Err(syn::Error::new_spanned(
            &root,
            "A GraphQL Subscription type must define one or more fields.",
        ));
    }

    Ok(quote! {
        #implementation

        #[allow(clippy::all, clippy::pedantic)]
        #[allow(unreachable_patterns, unused_variables)]
        impl ::graphql_orm::__private::root_object::GeneratedSubscriptionRoot for #root {
            const NAME: &'static ::std::primitive::str = #type_name;
            const FIELDS: &'static [::graphql_orm::__private::root_object::RootField] = &[#(#fields),*];
        }

        #[allow(clippy::all, clippy::pedantic)]
        #[allow(unreachable_patterns, unused_variables)]
        impl ::graphql_orm::async_graphql::SubscriptionType for #root {
            fn type_name() -> ::std::borrow::Cow<'static, ::std::primitive::str> {
                ::std::borrow::Cow::Borrowed(#type_name)
            }

            fn create_type_info(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::string::String {
                ::graphql_orm::__private::root_object::create_subscription_type_info::<Self>(registry)
            }

            fn create_field_stream<'__life>(
                &'__life self,
                ctx: &'__life ::graphql_orm::async_graphql::Context<'_>,
            ) -> ::std::option::Option<
                ::std::pin::Pin<
                    ::std::boxed::Box<
                        dyn ::graphql_orm::futures::Stream<
                                Item = ::graphql_orm::async_graphql::Response,
                            > + ::std::marker::Send
                            + '__life,
                    >,
                >,
            > {
                match ctx.item.node.name.node.as_str() {
                    #(#arms)*
                    _ => ::std::option::Option::None,
                }
            }
        }
    })
}

/// Try each entity resolver, the one with the most keys first.
fn find_entity_body(mut finders: Vec<(usize, TokenStream)>) -> TokenStream {
    if finders.is_empty() {
        return quote! {
            ::graphql_orm::graphql::wrapper_object::find_unkeyed_entity(ctx, params)
        };
    }
    // A stable sort, so resolvers with equally many keys keep their order.
    finders.sort_by_key(|(keys, _)| std::cmp::Reverse(*keys));
    let finders = finders.into_iter().map(|(_, finder)| finder);
    quote! {
        let ::std::option::Option::Some(representation) =
            ::graphql_orm::__private::root_object::representation(ctx, params)?
        else {
            return ::std::result::Result::Ok(::std::option::Option::None);
        };
        #(#finders)*
        ::std::result::Result::Ok(::std::option::Option::None)
    }
}

/// One static registry entry, in the order the attribute macro registers it.
pub(crate) fn root_field(
    name: &str,
    method: &ImplItemFn,
    output: &Type,
    args: &GraphqlArgs,
    arguments: &[Argument],
) -> syn::Result<TokenStream> {
    if args.desc.is_some() || args.secret || args.complexity.is_some() {
        return Err(unsupported(
            &method.sig,
            "unsupported generated root field attribute",
        ));
    }
    let description = optional_str(rustdoc(&method.attrs)?);
    let hidden = args.hidden;
    let requires_scopes = &args.requires_scopes;
    let directives = directives(&args.directives, "Directive_At_FIELD_DEFINITION");
    let arguments = arguments
        .iter()
        .map(|argument| {
            let GraphqlArgs {
                desc,
                secret,
                skip: false,
                entity: false,
                hidden: false,
                complexity: None,
                directives: applied,
                requires_scopes,
                ..
            } = &argument.args
            else {
                return Err(unsupported(
                    &argument.ident,
                    "unsupported generated root argument attribute",
                ));
            };
            if !requires_scopes.is_empty() {
                return Err(unsupported(
                    &argument.ident,
                    "unsupported generated root argument attribute",
                ));
            }
            let name = argument.name();
            let description = optional_str(desc.clone());
            let ty = &argument.ty;
            let directives = self::directives(applied, "Directive_At_ARGUMENT_DEFINITION");
            Ok(quote! {
                ::graphql_orm::__private::root_object::RootArgument {
                    name: #name,
                    description: #description,
                    type_info: <#ty as ::graphql_orm::async_graphql::InputType>::create_type_info,
                    secret: #secret,
                    directives: #directives,
                }
            })
        })
        .collect::<syn::Result<Vec<_>>>()?;
    Ok(quote! {
        ::graphql_orm::__private::root_object::RootField {
            name: #name,
            description: #description,
            arguments: &[#(#arguments),*],
            type_info: <#output as ::graphql_orm::async_graphql::OutputType>::create_type_info,
            hidden: #hidden,
            directives: #directives,
            requires_scopes: &[#(#requires_scopes),*],
        }
    })
}

/// Check the directive's location, register it and apply it.
fn directives(calls: &[DirectiveCall], location: &str) -> TokenStream {
    let location = syn::Ident::new(location, proc_macro2::Span::call_site());
    let entries = calls.iter().map(|call| {
        let path = &call.path;
        let args = &call.args;
        quote! {
            |registry| {
                <#path as ::graphql_orm::async_graphql::registry::location_traits::#location>::check();
                <#path as ::graphql_orm::async_graphql::TypeDirective>::register(&#path, registry);
                #path::apply(#args)
            }
        }
    });
    quote! { &[#(#entries),*] }
}

/// Parse the arguments in declaration order, then start the resolver.
pub(crate) fn dispatch_arm(name: &str, method: &ImplItemFn, arguments: &[Argument]) -> TokenStream {
    let resolver = &method.sig.ident;
    let context = context_argument(method);
    let names = arguments.iter().map(Argument::name);
    let types = arguments.iter().map(|argument| &argument.ty);
    quote! {
        #name => ::graphql_orm::__private::root_object::resolve(
            ctx,
            Self::#resolver(
                self,
                #context
                #(::graphql_orm::__private::root_object::argument::<#types>(ctx, #names)?,)*
            ),
        ),
    }
}

/// Parse the subscription field's arguments in declaration order, then run the
/// subscription resolver through the shared response stream adapter.
fn subscription_dispatch_arm(
    name: &str,
    method: &ImplItemFn,
    item_ty: &Type,
    arguments: &[Argument],
) -> TokenStream {
    let resolver = &method.sig.ident;
    let context = context_argument(method);
    let names = arguments.iter().map(Argument::name);
    let types = arguments.iter().map(|argument| &argument.ty);
    quote! {
        #name => ::std::option::Option::Some(
            ::graphql_orm::__private::root_object::subscription_stream::<#item_ty, _, _, _>(
                ctx,
                <Self as ::graphql_orm::__private::root_object::GeneratedSubscriptionRoot>::NAME,
                move || {
                    ::std::result::Result::Ok(Self::#resolver(
                        self,
                        #context
                        #(::graphql_orm::__private::root_object::subscription_argument::<#types>(ctx, #names)?,)*
                    ))
                },
            ),
        ),
    }
}

/// `T` of `impl ...::Stream<Item = T>`.
fn stream_item_type(method: &ImplItemFn, stream: &Type) -> syn::Result<Type> {
    if let Type::ImplTrait(opaque) = stream
        && opaque.bounds.len() == 1
        && let Some(TypeParamBound::Trait(bound)) = opaque.bounds.first()
        && let Some(segment) = bound.path.segments.last()
        && segment.ident == "Stream"
        && let PathArguments::AngleBracketed(arguments) = &segment.arguments
        && arguments.args.len() == 1
        && let Some(GenericArgument::AssocType(assoc)) = arguments.args.first()
        && assoc.ident == "Item"
    {
        return Ok(assoc.ty.clone());
    }
    Err(unsupported(
        &method.sig,
        "generated subscription resolvers return async_graphql::Result<impl Stream<Item = T>>",
    ))
}

fn entity_key(output: &Type, arguments: &[Argument]) -> TokenStream {
    let names = arguments.iter().map(Argument::name);
    let types = arguments.iter().map(|argument| &argument.ty);
    quote! {
        ::graphql_orm::__private::root_object::RootEntityKey {
            type_name: <#output as ::graphql_orm::async_graphql::OutputType>::type_name,
            type_info: <#output as ::graphql_orm::async_graphql::OutputType>::create_type_info,
            arguments: &[#(::graphql_orm::__private::root_object::RootEntityKeyArgument {
                name: #names,
                federation_fields: <#types as ::graphql_orm::async_graphql::InputType>::federation_fields,
            }),*],
        }
    }
}

/// Resolve the representation when it names the entity and has every key.
fn entity_finder(
    method: &ImplItemFn,
    output: &Type,
    arguments: &[Argument],
) -> syn::Result<TokenStream> {
    if arguments.is_empty() {
        return Err(unsupported(
            &method.sig,
            "Entity need to have at least one key.",
        ));
    }
    let resolver = &method.sig.ident;
    let context = context_argument(method);
    let idents = arguments
        .iter()
        .map(|argument| &argument.ident)
        .collect::<Vec<_>>();
    let names = arguments.iter().map(Argument::name);
    let types = arguments.iter().map(|argument| &argument.ty);
    Ok(quote! {
        if representation.names::<#output>() {
            if let (#(::std::option::Option::Some(#idents),)*) =
                (#(representation.key::<#types>(#names),)*)
            {
                return ::graphql_orm::__private::root_object::resolve(
                    ctx,
                    Self::#resolver(self, #context #(#idents),*),
                )
                .await;
            }
        }
    })
}

/// The context argument, unless the resolver takes `&self` alone.
fn context_argument(method: &ImplItemFn) -> Option<TokenStream> {
    method
        .sig
        .inputs
        .iter()
        .any(|input| {
            matches!(input, FnArg::Typed(argument) if matches!(argument.ty.as_ref(), Type::Reference(_)))
        })
        .then(|| quote! { ctx, })
}

/// `T` of the resolver's `async_graphql::Result<T>`.
pub(crate) fn result_value_type(method: &ImplItemFn) -> syn::Result<Type> {
    if let syn::ReturnType::Type(_, ty) = &method.sig.output
        && let Type::Path(path) = ty.as_ref()
        && let Some(segment) = path.path.segments.last()
        && segment.ident == "Result"
        && let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments
        && let Some(syn::GenericArgument::Type(value)) = arguments.args.first()
        && arguments.args.len() == 1
    {
        return Ok(value.clone());
    }
    Err(unsupported(
        &method.sig,
        "generated resolvers return async_graphql::Result",
    ))
}

/// The resolver's GraphQL arguments: everything after `&self` and the context.
pub(crate) fn take_arguments(method: &mut ImplItemFn) -> syn::Result<Vec<Argument>> {
    let mut arguments = Vec::new();
    for input in &mut method.sig.inputs {
        let FnArg::Typed(argument) = input else {
            continue;
        };
        // The async-graphql context is the only borrowed resolver parameter.
        if matches!(argument.ty.as_ref(), Type::Reference(_)) {
            continue;
        }
        let syn::Pat::Ident(pattern) = argument.pat.as_ref() else {
            return Err(unsupported(&argument.pat, "Must be a simple argument"));
        };
        arguments.push(Argument {
            ident: pattern.ident.clone(),
            ty: argument.ty.as_ref().clone(),
            args: take_graphql_args(&mut argument.attrs)?,
        });
    }
    Ok(arguments)
}

pub(crate) fn unsupported(tokens: impl quote::ToTokens, message: &str) -> syn::Error {
    syn::Error::new_spanned(tokens, message)
}

/// Remove and read every `#[graphql(...)]` attribute.
pub(crate) fn take_graphql_args(attrs: &mut Vec<Attribute>) -> syn::Result<GraphqlArgs> {
    let mut args = GraphqlArgs::default();
    let (graphql, kept) = std::mem::take(attrs)
        .into_iter()
        .partition::<Vec<_>, _>(|attr| attr.path().is_ident("graphql"));
    *attrs = kept;
    for attr in graphql {
        for meta in attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)? {
            read_graphql_arg(&mut args, &meta)?;
        }
    }
    Ok(args)
}

fn read_graphql_arg(args: &mut GraphqlArgs, meta: &Meta) -> syn::Result<()> {
    let rejected = || unsupported(meta, "unsupported generated root attribute");
    let key = meta.path().get_ident().ok_or_else(rejected)?.to_string();
    match meta {
        Meta::Path(_) => match key.as_str() {
            "secret" => args.secret = true,
            "skip" => args.skip = true,
            "entity" => args.entity = true,
            _ => return Err(rejected()),
        },
        Meta::NameValue(value) => match (key.as_str(), &value.value) {
            ("directive", Expr::Call(call)) => {
                args.directives.push(DirectiveCall {
                    path: directive_path(&call.func).ok_or_else(rejected)?,
                    args: call.args.clone(),
                });
            }
            ("visible", Expr::Lit(literal)) => match &literal.lit {
                Lit::Bool(visible) => args.hidden = !visible.value,
                _ => return Err(rejected()),
            },
            (key, Expr::Lit(literal)) => {
                let Lit::Str(text) = &literal.lit else {
                    return Err(rejected());
                };
                match key {
                    "name" => args.name = Some(text.value()),
                    "complexity" => args.complexity = Some(text.value()),
                    "desc" => args.desc = Some(text.value()),
                    "requires_scopes" => args.requires_scopes.push(text.value()),
                    _ => return Err(rejected()),
                }
            }
            _ => return Err(rejected()),
        },
        Meta::List(_) => return Err(rejected()),
    }
    Ok(())
}

/// `path::to::directive` of `path::to::directive::apply`.
fn directive_path(function: &Expr) -> Option<syn::Path> {
    let Expr::Path(function) = function else {
        return None;
    };
    let mut path = function.path.clone();
    if path.segments.pop()?.value().ident != "apply" {
        return None;
    }
    path.segments.pop_punct()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(body: TokenStream) -> syn::Result<String> {
        expand_roots(quote! {
            pub struct RecordQueries;

            #[::graphql_orm::async_graphql::Object]
            impl RecordQueries { #body }

            impl Record { fn untouched() {} }
        })
        .map(|tokens| {
            // Compare without the formatter's spacing.
            tokens.to_string().replace(' ', "")
        })
    }

    fn refused(body: TokenStream) -> String {
        expanded(body).expect_err("the root is refused").to_string()
    }

    #[test]
    fn metadata_and_resolver_signature_survive() {
        let output = expanded(quote! {
            #[doc = " Read one record "]
            #[graphql(
                name = "record",
                visible = false,
                requires_scopes = "a b",
                requires_scopes = "c",
                directive = ::host::checked::apply(),
            )]
            async fn get_by_id(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                #[graphql(name = "id", desc = " Id ", secret, directive = ::host::marked::apply())]
                id: String,
                #[graphql(name = "count")] count: Option<i64>,
            ) -> ::graphql_orm::async_graphql::Result<Option<Record>> { body(ctx, id, count) }
        })
        .unwrap();
        for expected in [
            // The field entry: the doc comment is trimmed, the argument text is not.
            "name:\"record\"",
            "description:::std::option::Option::Some(\"Readonerecord\")",
            "hidden:true",
            "requires_scopes:&[\"ab\",\"c\"]",
            "<::host::checkedas::graphql_orm::async_graphql::registry::location_traits::Directive_At_FIELD_DEFINITION>::check();",
            "<::host::checkedas::graphql_orm::async_graphql::TypeDirective>::register(&::host::checked,registry);",
            "::host::checked::apply()",
            "description:::std::option::Option::Some(\"Id\")",
            "secret:true",
            "Directive_At_ARGUMENT_DEFINITION",
            // The resolver keeps its signature and body without the attributes.
            "asyncfnget_by_id(&self,ctx:&::graphql_orm::async_graphql::Context<'_>,id:String,count:Option<i64>,)->::graphql_orm::async_graphql::Result<Option<Record>>{body(ctx,id,count)}",
            // Arguments parse in declaration order, then the resolver starts.
            "Self::get_by_id(self,ctx,::graphql_orm::__private::root_object::argument::<String>(ctx,\"id\")?,::graphql_orm::__private::root_object::argument::<Option<i64>>(ctx,\"count\")?,)",
            "implRecord{fnuntouched(){}}",
        ] {
            assert!(output.contains(expected), "missing {expected} in {output}");
        }
        assert!(!output.contains("async_graphql::Object]"));
        assert!(!output.contains("#[graphql("));
        assert!(output.contains("find_unkeyed_entity"));
    }

    #[test]
    fn entity_resolvers_with_more_keys_are_tried_first() {
        let output = expanded(quote! {
            #[graphql(entity)]
            async fn by_id(&self, ctx: &Context<'_>, #[graphql(name = "id")] id: String)
                -> Result<Option<Record>> { todo() }
            #[graphql(entity)]
            async fn by_pair(
                &self, ctx: &Context<'_>,
                #[graphql(name = "tenant")] tenant: String,
                #[graphql(name = "code")] code: i32,
            ) -> Result<Option<Record>> { todo() }
        })
        .unwrap();
        let pair = output.find("Self::by_pair(self,ctx,tenant,code)").unwrap();
        let id = output.find("Self::by_id(self,ctx,id)").unwrap();
        assert!(pair < id);
        // Registration keeps declaration order.
        let entities = &output[output.find("constENTITIES").unwrap()..];
        assert!(entities.find("\"id\"").unwrap() < entities.find("\"tenant\"").unwrap());
        // An entity resolver is not a root field.
        assert!(output.contains(
            "constFIELDS:&'static[::graphql_orm::__private::root_object::RootField]=&[];"
        ));
    }

    #[test]
    fn skipped_methods_stay_ordinary_rust() {
        let output = expanded(quote! {
            #[graphql(skip, name = "hidden")]
            async fn hidden(&self, ctx: &Context<'_>, #[graphql(name = "id")] id: String)
                -> Result<bool> { todo() }
            #[graphql(name = "shown")]
            async fn shown(&self) -> Result<bool> { todo() }
        })
        .unwrap();
        // A resolver may take `&self` alone, as the write placeholder does.
        assert!(output.contains("Self::shown(self,)"));
        assert!(output.contains("asyncfnhidden("));
        assert!(!output.contains("\"hidden\""));
        assert!(output.contains("\"shown\""));
    }

    /// Metadata this emitter does not carry must fail, never disappear.
    #[test]
    fn unsupported_metadata_is_refused() {
        for attribute in [
            quote!(guard = "Admin"),
            quote!(complexity = 5),
            quote!(complexity = "5"),
            quote!(deprecation = "old"),
            quote!(deprecation),
            quote!(cache_control(max_age = 5)),
            quote!(visible = "check"),
            quote!(shareable),
            quote!(tag = "internal"),
            quote!(directive = "checked"),
            quote!(directive = checked::other(1)),
            quote!(secret),
        ] {
            let error = refused(quote! {
                #[graphql(name = "record", #attribute)]
                async fn record(&self, ctx: &Context<'_>) -> Result<bool> { todo() }
            });
            assert!(
                error.contains("unsupported generated root"),
                "{attribute}: {error}"
            );
        }
        for attribute in [
            quote!(default = 1),
            quote!(default),
            quote!(validator(max_length = 5)),
            quote!(process_with = "trim"),
            quote!(visible = false),
            quote!(key),
        ] {
            let error = refused(quote! {
                #[graphql(name = "record")]
                async fn record(
                    &self, ctx: &Context<'_>, #[graphql(name = "id", #attribute)] id: i32,
                ) -> Result<bool> { todo() }
            });
            assert!(
                error.contains("unsupported generated root"),
                "{attribute}: {error}"
            );
        }
        assert!(refused(quote! {}).contains("must define one or more fields"));
        assert!(
            refused(quote! {
                #[graphql(name = "record")]
                async fn record(&self, ctx: &Context<'_>) -> bool { true }
            })
            .contains("return async_graphql::Result")
        );
    }

    /// Upstream applies the attribute's own arguments to the whole object, and
    /// a guard there protects every field.
    #[test]
    fn object_attribute_arguments_are_refused() {
        for attribute in [
            quote!(Object(guard = "Admin")),
            quote!(Object(name = "Other")),
            quote!(Object(serial)),
            quote!(Object()),
            quote!(Object = "Other"),
        ] {
            let error = expand_roots(quote! {
                #[::graphql_orm::async_graphql::#attribute]
                impl RecordQueries {
                    #[graphql(name = "record")]
                    async fn record(&self, ctx: &Context<'_>) -> Result<bool> { todo() }
                }
            })
            .expect_err("the root is refused");
            assert!(
                error
                    .to_string()
                    .contains("unsupported generated root object attribute"),
                "{attribute}: {error}"
            );
        }
    }

    /// Upstream repeats a method's `cfg` on its registry entry and dispatch.
    #[test]
    fn conditional_root_methods_are_refused() {
        for attribute in [
            quote!(cfg(feature = "extra")),
            quote!(cfg_attr(feature = "extra", graphql(guard = "Admin"))),
        ] {
            for method in [
                quote! {
                    #[#attribute]
                    #[graphql(name = "record")]
                    async fn record(&self, ctx: &Context<'_>) -> Result<bool> { todo() }
                },
                quote! {
                    #[graphql(entity)]
                    #[#attribute]
                    async fn record(&self, ctx: &Context<'_>, id: i32) -> Result<bool> { todo() }
                },
                quote! {
                    #[graphql(name = "record")]
                    async fn record(
                        &self, ctx: &Context<'_>, #[#attribute] #[graphql(name = "id")] id: i32,
                    ) -> Result<bool> { todo() }
                },
            ] {
                let error = refused(method);
                assert!(
                    error.contains("unsupported generated root method attribute"),
                    "{attribute}: {error}"
                );
            }
        }
    }

    /// No generated query or mutation root expands `#[Object]` in the host
    /// crate, whichever write surface the entity has.
    #[test]
    fn generated_roots_are_hand_emitted() {
        let backend = if cfg!(feature = "sqlite") {
            "sqlite"
        } else if cfg!(feature = "postgres") {
            "postgres"
        } else {
            "mssql"
        };
        // SQL Server entities have generated writes only when declared writable.
        let without_queries = if backend == "mssql" {
            quote!(queries = false, schema_policy = "external_writable")
        } else {
            quote!(queries = false)
        };
        for options in [
            quote!(keyset = "id asc", aggregate = true, federation_key),
            quote!(append_only = true),
            quote!(schema_policy = "external_read_only"),
            without_queries,
            quote!(mutations = false),
        ] {
            let input: syn::DeriveInput = syn::parse_quote! {
                #[graphql_entity(backend = #backend, table = "records", plural = "Records", #options)]
                struct Record { #[primary_key] #[sortable] id: String, name: String }
            };
            let Ok(generated) = crate::operations::generate_graphql_operations(&input) else {
                panic!("{options} does not generate");
            };
            let before = generated.to_string().replace(' ', "");
            let roots = before.matches("::async_graphql::Object]").count();
            let subscriptions = before.matches("::async_graphql::Subscription]").count();
            assert!(roots > 0, "{options} generates no root");
            let after = expand_roots(generated)
                .unwrap()
                .to_string()
                .replace(' ', "");
            assert!(!after.contains("::async_graphql::Object]"), "{options}");
            assert!(
                !after.contains("::async_graphql::Subscription]"),
                "{options}"
            );
            assert_eq!(
                after.matches("root_object::GeneratedRootObjectfor").count(),
                roots,
                "{options}"
            );
            assert_eq!(
                after
                    .matches("root_object::GeneratedSubscriptionRootfor")
                    .count(),
                subscriptions,
                "{options}"
            );
        }
    }

    fn expanded_subscription(body: TokenStream) -> syn::Result<String> {
        expand_roots(quote! {
            pub struct RecordSubscriptions;

            #[::graphql_orm::async_graphql::Subscription]
            impl RecordSubscriptions { #body }
        })
        .map(|tokens| tokens.to_string().replace(' ', ""))
    }

    fn refused_subscription(body: TokenStream) -> String {
        expanded_subscription(body)
            .expect_err("the subscription root is refused")
            .to_string()
    }

    #[test]
    fn subscription_metadata_and_resolver_signature_survive() {
        let output = expanded_subscription(quote! {
            #[doc = " Observe record changes "]
            #[graphql(
                name = "recordChanged",
                directive = ::host::auth::apply(),
                directive = ::host::changed_where::apply(
                    ::std::vec![::std::string::String::from("name:String")],
                    ::std::string::String::from("eq"),
                    500u32,
                ),
            )]
            async fn on_changed(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                #[graphql(name = "key", desc = " Key ")] key: Option<String>,
            ) -> ::graphql_orm::async_graphql::Result<
                impl ::graphql_orm::futures::Stream<
                    Item = ::graphql_orm::async_graphql::Result<RecordEvent>,
                >,
            > {
                open(ctx, key).await
            }
        })
        .unwrap();
        for expected in [
            "impl::graphql_orm::__private::root_object::GeneratedSubscriptionRootforRecordSubscriptions",
            "constNAME:&'static::std::primitive::str=\"RecordSubscriptions\";",
            "name:\"recordChanged\"",
            "description:::std::option::Option::Some(\"Observerecordchanges\")",
            "requires_scopes:&[]",
            "<::host::authas::graphql_orm::async_graphql::registry::location_traits::Directive_At_FIELD_DEFINITION>::check();",
            "::host::auth::apply()",
            "<::host::changed_whereas::graphql_orm::async_graphql::registry::location_traits::Directive_At_FIELD_DEFINITION>::check();",
            "::host::changed_where::apply(::std::vec![::std::string::String::from(\"name:String\")],::std::string::String::from(\"eq\"),500u32,)",
            "type_info:<::graphql_orm::async_graphql::Result<RecordEvent>as::graphql_orm::async_graphql::OutputType>::create_type_info",
            "description:::std::option::Option::Some(\"Key\")",
            "impl::graphql_orm::async_graphql::SubscriptionTypeforRecordSubscriptions",
            "create_subscription_type_info::<Self>(registry)",
            "subscription_stream::<::graphql_orm::async_graphql::Result<RecordEvent>,_,_,_>",
            "subscription_argument::<Option<String>>(ctx,\"key\")?",
            "asyncfnon_changed(&self,ctx:&::graphql_orm::async_graphql::Context<'_>,key:Option<String>,)",
        ] {
            assert!(output.contains(expected), "missing {expected} in {output}");
        }
        assert!(!output.contains("async_graphql::Subscription]"));
        assert!(!output.contains("#[graphql("));
    }

    #[test]
    fn unsupported_subscription_roots_are_refused() {
        for attribute in [
            quote!(Subscription(guard = "Admin")),
            quote!(Subscription(name = "Other")),
            quote!(Subscription()),
            quote!(Subscription = "Other"),
        ] {
            let error = expand_roots(quote! {
                #[::graphql_orm::async_graphql::#attribute]
                impl RecordSubscriptions {
                    #[graphql(name = "recordChanged")]
                    async fn on_changed(&self, ctx: &Context<'_>)
                        -> Result<impl Stream<Item = Result<bool>>> { todo() }
                }
            })
            .expect_err("the subscription root is refused");
            assert!(
                error
                    .to_string()
                    .contains("unsupported generated root subscription attribute"),
                "{attribute}: {error}"
            );
        }
        assert!(refused_subscription(quote! {}).contains("must define one or more fields"));
        assert!(
            refused_subscription(quote! {
                #[graphql(entity)]
                async fn on_changed(&self, ctx: &Context<'_>)
                    -> Result<impl Stream<Item = Result<bool>>> { todo() }
            })
            .contains("unsupported generated root subscription attribute")
        );
        assert!(
            refused_subscription(quote! {
                #[graphql(name = "recordChanged", requires_scopes = "a")]
                async fn on_changed(&self, ctx: &Context<'_>)
                    -> Result<impl Stream<Item = Result<bool>>> { todo() }
            })
            .contains("unsupported generated root subscription attribute")
        );
        assert!(
            refused_subscription(quote! {
                #[graphql(name = "recordChanged")]
                async fn on_changed(&self, ctx: &Context<'_>) -> Result<bool> { todo() }
            })
            .contains("Result<impl Stream<Item = T>>")
        );
        assert!(
            refused_subscription(quote! {
                #[cfg(feature = "extra")]
                #[graphql(name = "recordChanged")]
                async fn on_changed(&self, ctx: &Context<'_>)
                    -> Result<impl Stream<Item = Result<bool>>> { todo() }
            })
            .contains("unsupported generated root method attribute")
        );
    }

    #[test]
    fn generated_subscription_roots_with_options_are_hand_emitted() {
        let backend = if cfg!(feature = "sqlite") {
            "sqlite"
        } else if cfg!(feature = "postgres") {
            "postgres"
        } else {
            "mssql"
        };
        let input: syn::DeriveInput = syn::parse_quote! {
            #[graphql_entity(
                backend = #backend,
                table = "feeds",
                plural = "Feeds",
                auth = "required",
                changed_started = true,
                changed_replay = true
            )]
            #[graphql_orm(operation_authorization(
                categories = ["subscription"],
                all_scopes = ["feeds.read"]
            ))]
            struct Feed {
                #[primary_key]
                #[filterable(type = "string")]
                #[subscription_filterable]
                id: String,
                #[filterable(type = "string")]
                #[subscription_filterable]
                channel: String,
            }
        };
        let generated = crate::operations::generate_graphql_operations(&input).unwrap();
        let before = generated.to_string().replace(' ', "");
        assert_eq!(before.matches("::async_graphql::Subscription]").count(), 1);
        let after = expand_roots(generated)
            .unwrap()
            .to_string()
            .replace(' ', "");
        assert!(!after.contains("::async_graphql::Subscription]"));
        assert_eq!(
            after
                .matches("root_object::GeneratedSubscriptionRootfor")
                .count(),
            1
        );
        assert!(after.contains("changed_where_directive::apply("));
    }
}
