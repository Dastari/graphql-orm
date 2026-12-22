//! Hand-emitted impls for generated relation and identity fields (#677).
//!
//! `relations` still writes the resolvers as a
//! `#[async_graphql::ComplexObject]` impl on the entity, or as an
//! `#[async_graphql::Object]` impl on the wrapper that
//! `#[graphql_complex_object]` flattens. As the last step of the derive,
//! [`expand_relations`] replaces those attributes with the impls they would
//! have produced: a static field table and thin dispatch over
//! `graphql_orm::__private::relation_object`.
//!
//! The resolver methods keep their signatures and bodies, so every
//! authentication, policy, visibility and residual check still runs after
//! argument parsing and inside the resolver.
//!
//! Only the attributes the generators use are accepted. Anything else is a
//! generator bug and fails the expansion rather than losing metadata.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Attribute, Expr, ExprLit, ImplItem, Item, ItemImpl, Lit, Meta, Type};

use crate::root_object::{
    Argument, dispatch_arm, refuse_conditional, result_value_type, root_field, take_arguments,
    take_graphql_args, unsupported,
};
use crate::wrapper_object::rustdoc;

/// Complexity of a generated to-one relation field.
pub(crate) const TO_ONE_COMPLEXITY: &str = "2 + child_complexity";
/// Complexity of a generated to-many relation field.
pub(crate) const TO_MANY_COMPLEXITY: &str = "{ let requested = page.as_ref().and_then(|page| page.limit).unwrap_or(::graphql_orm::graphql::orm::PaginationConfig::DEFAULT_LIMIT); let capped = requested.max(0).min(::graphql_orm::graphql::orm::page_complexity_maximum()); 2 + (capped as usize).saturating_mul(child_complexity) }";

enum ObjectAttribute {
    /// `#[async_graphql::ComplexObject]` on the entity.
    Complex,
    /// `#[async_graphql::Object(name = "...")]` on the flattened wrapper.
    Wrapper(String),
}

/// Replace the async-graphql attribute on every generated relation impl.
pub(crate) fn expand_relations(tokens: TokenStream) -> syn::Result<TokenStream> {
    let file: syn::File = syn::parse2(tokens)?;
    let mut output = TokenStream::new();
    for mut item in file.items {
        let expanded = match &mut item {
            Item::Impl(implementation) => match take_object_attribute(implementation)? {
                Some(attribute) => Some(expand(implementation, attribute)?),
                None => None,
            },
            _ => None,
        };
        output.extend(expanded.unwrap_or_else(|| quote! { #item }));
    }
    Ok(output)
}

/// Remove the attribute this module replaces, if the impl has one.
///
/// `#[Object(extends)]`, the whole object of a schema-only entity, stays with
/// async-graphql.
fn take_object_attribute(implementation: &mut ItemImpl) -> syn::Result<Option<ObjectAttribute>> {
    let mut found = None;
    let mut kept = Vec::with_capacity(implementation.attrs.len());
    for attribute in std::mem::take(&mut implementation.attrs) {
        match object_attribute(&attribute)? {
            Some(_) if found.is_some() => {
                return Err(unsupported(
                    &attribute,
                    "unsupported generated relation object attribute",
                ));
            }
            Some(object) => found = Some(object),
            None => kept.push(attribute),
        }
    }
    implementation.attrs = kept;
    Ok(found)
}

fn object_attribute(attribute: &Attribute) -> syn::Result<Option<ObjectAttribute>> {
    let segments = &attribute.path().segments;
    if !segments
        .iter()
        .any(|segment| segment.ident == "async_graphql")
    {
        return Ok(None);
    }
    let object = segments
        .last()
        .is_some_and(|segment| segment.ident == "Object");
    let complex = segments
        .last()
        .is_some_and(|segment| segment.ident == "ComplexObject");
    match &attribute.meta {
        Meta::Path(_) if complex => return Ok(Some(ObjectAttribute::Complex)),
        Meta::List(list) if object => match list.parse_args::<Meta>()? {
            Meta::Path(option) if option.is_ident("extends") => return Ok(None),
            Meta::NameValue(option) if option.path.is_ident("name") => {
                if let Expr::Lit(ExprLit {
                    lit: Lit::Str(name),
                    ..
                }) = &option.value
                {
                    return Ok(Some(ObjectAttribute::Wrapper(name.value())));
                }
            }
            _ => {}
        },
        _ => {}
    }
    Err(unsupported(
        attribute,
        "unsupported generated relation object attribute",
    ))
}

fn expand(implementation: &mut ItemImpl, attribute: ObjectAttribute) -> syn::Result<TokenStream> {
    let object = implementation.self_ty.clone();
    let generics = implementation.generics.clone();
    if generics.type_params().next().is_some()
        || generics.const_params().next().is_some()
        || generics.where_clause.is_some()
    {
        return Err(unsupported(
            &object,
            "generated relation objects are not generic",
        ));
    }
    if rustdoc(&implementation.attrs)?.is_some() {
        return Err(unsupported(
            &object,
            "generated relation objects have no description",
        ));
    }

    let mut fields = Vec::new();
    let mut arms = Vec::new();
    for item in &mut implementation.items {
        let ImplItem::Fn(method) = item else {
            continue;
        };
        refuse_conditional(method)?;
        let mut args = take_graphql_args(&mut method.attrs)?;
        let arguments = take_arguments(method)?;
        if args.skip || args.entity {
            return Err(unsupported(
                &method.sig,
                "unsupported generated relation field attribute",
            ));
        }
        if method.sig.asyncness.is_none() {
            return Err(unsupported(&method.sig, "generated resolvers are async"));
        }
        let name = args
            .name
            .clone()
            .ok_or_else(|| unsupported(&method.sig, "generated relation fields are named"))?;
        let complexity = match args.complexity.take() {
            Some(complexity) => complexity_function(&method.sig, &complexity, &arguments)?,
            None => quote! { ::std::option::Option::None },
        };
        let output = result_value_type(method)?;
        let field = root_field(&name, method, &output, &args, &arguments)?;
        fields.push(quote! {
            ::graphql_orm::__private::relation_object::RelationField {
                field: #field,
                complexity: #complexity,
            }
        });
        arms.push(dispatch_arm(&name, method, &arguments));
    }
    if fields.is_empty() {
        return Err(unsupported(
            &object,
            "a generated relation object defines one or more fields",
        ));
    }

    let (impl_generics, _, _) = generics.split_for_impl();
    let object_impl = match attribute {
        ObjectAttribute::Complex => complex_object_impl(&object),
        ObjectAttribute::Wrapper(name) => wrapper_impl(&object, &generics, &name),
    };
    Ok(quote! {
        #implementation

        #[allow(clippy::all, clippy::pedantic)]
        #[allow(unreachable_patterns, unused_variables)]
        impl #impl_generics ::graphql_orm::__private::relation_object::GeneratedRelationFields
            for #object
        {
            const FIELDS: &'static [::graphql_orm::__private::relation_object::RelationField] =
                &[#(#fields),*];

            // Generate code for the boxed resolvers where a schema polls the
            // object, not eagerly in every crate that declares an entity.
            #[inline]
            fn start<'__ctx>(
                &'__ctx self,
                ctx: &'__ctx ::graphql_orm::async_graphql::Context<'__ctx>,
            ) -> ::graphql_orm::__private::root_object::RootResolution<'__ctx> {
                ::std::result::Result::Ok(::std::option::Option::Some(
                    match ctx.item.node.name.node.as_str() {
                        #(#arms)*
                        _ => return ::std::result::Result::Ok(::std::option::Option::None),
                    },
                ))
            }
        }

        #object_impl
    })
}

fn complex_object_impl(object: &Type) -> TokenStream {
    let resolve_field = resolve_field_method();
    quote! {
        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::ComplexObject for #object {
            fn fields(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::vec::Vec<(
                ::std::string::String,
                ::graphql_orm::async_graphql::registry::MetaField,
            )> {
                ::graphql_orm::__private::relation_object::complex_fields::<Self>(registry)
            }

            #resolve_field
        }
    }
}

fn wrapper_impl(object: &Type, generics: &syn::Generics, name: &str) -> TokenStream {
    let (impl_generics, _, _) = generics.split_for_impl();
    let resolve_field = resolve_field_method();
    quote! {
        #[allow(clippy::all, clippy::pedantic)]
        impl #impl_generics ::graphql_orm::async_graphql::resolver_utils::ContainerType for #object {
            #resolve_field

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
        impl #impl_generics ::graphql_orm::async_graphql::OutputType for #object {
            fn type_name() -> ::std::borrow::Cow<'static, ::std::primitive::str> {
                ::std::borrow::Cow::Borrowed(#name)
            }

            fn create_type_info(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::string::String {
                ::graphql_orm::__private::relation_object::create_type_info::<Self>(registry, #name)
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

        impl #impl_generics ::graphql_orm::async_graphql::ObjectType for #object {}
    }
}

fn resolve_field_method() -> TokenStream {
    quote! {
        async fn resolve_field(
            &self,
            ctx: &::graphql_orm::async_graphql::Context<'_>,
        ) -> ::graphql_orm::async_graphql::ServerResult<
            ::std::option::Option<::graphql_orm::async_graphql::Value>,
        > {
            ::graphql_orm::__private::relation_object::resolve_field(self, ctx).await
        }
    }
}

/// The shared function for a generated complexity expression.
fn complexity_function(
    signature: &syn::Signature,
    complexity: &str,
    arguments: &[Argument],
) -> syn::Result<TokenStream> {
    if complexity == TO_ONE_COMPLEXITY {
        return Ok(quote! {
            ::std::option::Option::Some(::graphql_orm::__private::relation_object::to_one_complexity)
        });
    }
    let page = arguments.iter().find(|argument| argument.ident == "page");
    if complexity == TO_MANY_COMPLEXITY
        && let Some(page) = page
    {
        let name = page.name();
        return Ok(quote! {
            ::std::option::Option::Some(|ctx, variables, field, child_complexity| {
                ::graphql_orm::__private::relation_object::to_many_complexity(
                    ctx, variables, field, child_complexity, #name,
                )
            })
        });
    }
    Err(unsupported(
        signature,
        "unsupported generated relation field complexity",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded(attribute: TokenStream, body: TokenStream) -> syn::Result<String> {
        expand_relations(quote! {
            #attribute
            impl Shelf { #body }

            impl Shelf { fn untouched() {} }
        })
        .map(|tokens| tokens.to_string().replace(' ', ""))
    }

    fn complex() -> TokenStream {
        quote! { #[::graphql_orm::async_graphql::ComplexObject] }
    }

    fn to_one(attribute: TokenStream) -> TokenStream {
        quote! {
            #attribute
            async fn keeper(&self, ctx: &Context<'_>) -> Result<Option<Person>> { body(ctx) }
        }
    }

    fn refused(attribute: TokenStream, body: TokenStream) -> String {
        expanded(attribute, body)
            .expect_err("the relation object is refused")
            .to_string()
    }

    #[test]
    fn fields_keep_their_names_arguments_and_complexity() {
        let output = expanded(
            complex(),
            quote! {
                #[doc = " Who keeps it "]
                #[graphql(name = "chief", complexity = #TO_ONE_COMPLEXITY)]
                async fn keeper(&self, ctx: &Context<'_>) -> Result<Option<Person>> { body(ctx) }
                #[graphql(name = "books", complexity = #TO_MANY_COMPLEXITY)]
                async fn books(
                    &self,
                    ctx: &Context<'_>,
                    #[graphql(name = "Where")] where_input: Option<BookFilter>,
                    #[graphql(name = "Page")] page: Option<PageInput>,
                ) -> Result<BookConnection> { body(ctx, where_input, page) }
                #[graphql(name = "nodeId")]
                async fn node_id(&self, ctx: &Context<'_>) -> Result<ID> { body(ctx) }
            },
        )
        .unwrap();
        for expected in [
            "name:\"chief\"",
            "Some(\"Whokeepsit\")",
            "Some(::graphql_orm::__private::relation_object::to_one_complexity)",
            // The page argument is read under the name the field declares.
            "to_many_complexity(ctx,variables,field,child_complexity,\"Page\",)",
            "complexity:::std::option::Option::None",
            "root_object::argument::<Option<BookFilter>>(ctx,\"Where\")?,::graphql_orm::__private::root_object::argument::<Option<PageInput>>(ctx,\"Page\")?",
            "asyncfnkeeper(&self,ctx:&Context<'_>)->Result<Option<Person>>{body(ctx)}",
            "impl::graphql_orm::async_graphql::ComplexObjectforShelf",
            "implShelf{fnuntouched(){}}",
        ] {
            assert!(output.contains(expected), "missing {expected} in {output}");
        }
        assert!(!output.contains("ComplexObject]"));
        assert!(!output.contains("#[graphql("));
    }

    #[test]
    fn the_flattened_wrapper_is_a_named_object() {
        let output = expanded(
            quote! { #[::graphql_orm::async_graphql::Object(name = "ShelfGeneratedRelations")] },
            to_one(quote! { #[graphql(name = "keeper")] }),
        )
        .unwrap();
        assert!(output.contains("Cow::Borrowed(\"ShelfGeneratedRelations\")"));
        assert!(output.contains("async_graphql::ObjectTypeforShelf{}"));
        assert!(!output.contains("ComplexObjectforShelf"));
    }

    #[test]
    fn schema_only_objects_stay_with_the_attribute_macro() {
        let output = expanded(
            quote! { #[::graphql_orm::async_graphql::Object(extends)] },
            to_one(quote! { #[graphql(name = "keeper", complexity = "anything")] }),
        )
        .unwrap();
        assert!(output.contains("#[::graphql_orm::async_graphql::Object(extends)]"));
        assert!(output.contains("complexity=\"anything\""));
    }

    #[test]
    fn unknown_declarations_are_refused() {
        for (attribute, field, expected) in [
            (
                quote! { #[::graphql_orm::async_graphql::Object] },
                quote! { #[graphql(name = "keeper")] },
                "unsupported generated relation object attribute",
            ),
            (
                quote! { #[::graphql_orm::async_graphql::ComplexObject(guard = "g()")] },
                quote! { #[graphql(name = "keeper")] },
                "unsupported generated relation object attribute",
            ),
            (complex(), quote! {}, "generated relation fields are named"),
            (
                complex(),
                quote! { #[graphql(name = "keeper", complexity = "3 + child_complexity")] },
                "unsupported generated relation field complexity",
            ),
            // The to-many expression needs a page argument to read.
            (
                complex(),
                quote! { #[graphql(name = "keeper", complexity = #TO_MANY_COMPLEXITY)] },
                "unsupported generated relation field complexity",
            ),
            (
                complex(),
                quote! { #[graphql(name = "keeper", secret)] },
                "unsupported generated root field attribute",
            ),
            (
                complex(),
                quote! { #[graphql(entity)] },
                "unsupported generated relation field attribute",
            ),
        ] {
            assert_eq!(refused(attribute, to_one(field)), expected);
        }
        assert_eq!(
            refused(complex(), quote! {}),
            "a generated relation object defines one or more fields"
        );
        // A guard is refused by the shared attribute reader.
        expanded(
            complex(),
            to_one(quote! { #[graphql(name = "keeper", guard = "g()")] }),
        )
        .expect_err("a guard would be lost");
    }
}
