//! Hand-emitted `InputType`/`InputObjectType` and `EnumType` impls for
//! generated GraphQL inputs and enums (#677).
//!
//! Replaces `#[derive(async_graphql::InputObject)]` and
//! `#[derive(async_graphql::Enum)]` on generated types so their registry,
//! federation-field, parsing, and serialization glue is type-checked once in
//! `graphql_orm::graphql::input_object` rather than once per entity in the
//! host crate.

use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Attribute, Expr, ExprLit, Fields, ItemEnum, ItemStruct, Lit, LitStr, Meta};

use crate::naming::async_graphql_rename;

/// Rewrite one generated input struct: drop its `#[graphql]` attributes and
/// emit the `InputType` + `InputObjectType` impls the derive would have.
pub(crate) fn input_object(tokens: TokenStream) -> TokenStream {
    match expand_input_object(tokens) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    }
}

/// Rewrite one generated GraphQL enum: drop its `#[graphql]` attributes and
/// emit the `EnumType` + `InputType` + `OutputType` + `From<T> for Value`
/// impls the `Enum` derive would have.
pub(crate) fn graphql_enum(tokens: TokenStream) -> TokenStream {
    match expand_enum(tokens) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    }
}

enum FieldAttr {
    Name(String),
    Skip,
}

fn expand_input_object(tokens: TokenStream) -> syn::Result<TokenStream> {
    let mut item = syn::parse2::<ItemStruct>(tokens)?;
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new(
            item.generics.span(),
            "generated input objects are not generic",
        ));
    }
    let mut type_name = None;
    let mut rename_fields = None;
    for (key, value) in take_struct_graphql_args(&mut item.attrs)? {
        match key.to_string().as_str() {
            "name" | "input_name" => type_name = Some(value),
            "rename_fields" => rename_fields = Some(value),
            _ => {
                return Err(syn::Error::new(
                    key.span(),
                    "unsupported generated input object attribute",
                ));
            }
        }
    }
    let ident = item.ident.clone();
    let type_name =
        type_name.unwrap_or_else(|| async_graphql_rename(&ident.to_string(), Some("PascalCase")));
    let type_description = optional_str(rustdoc(&item.attrs)?);

    let Fields::Named(fields) = &mut item.fields else {
        return Err(syn::Error::new(
            item.fields.span(),
            "generated input objects have named fields",
        ));
    };

    let mut schema_fields = Vec::new();
    let mut parse_fields = Vec::new();
    let mut to_value_fields = Vec::new();
    let mut any_field = false;

    for field in &mut fields.named {
        let mut field_name = None;
        let mut skip = false;
        for attr in take_field_graphql_args(&mut field.attrs)? {
            match attr {
                FieldAttr::Name(name) => field_name = Some(name),
                FieldAttr::Skip => skip = true,
            }
        }
        let field_ident = field.ident.clone().expect("named field");
        if skip {
            parse_fields.push(quote! {
                #field_ident: ::std::default::Default::default()
            });
            any_field = true;
            continue;
        }
        let field_name = field_name.unwrap_or_else(|| {
            let rust_name = syn::ext::IdentExt::unraw(&field_ident).to_string();
            async_graphql_rename(&rust_name, rename_fields.as_deref())
        });
        let description = optional_str(rustdoc(&field.attrs)?);
        let ty = &field.ty;

        schema_fields.push(quote! {
            ::graphql_orm::graphql::input_object::InputField {
                name: #field_name,
                description: #description,
                type_info: <#ty as ::graphql_orm::async_graphql::InputType>::create_type_info,
                federation_fields: <#ty as ::graphql_orm::async_graphql::InputType>::federation_fields,
            }
        });
        parse_fields.push(quote! {
            #field_ident: ::graphql_orm::graphql::input_object::parse_field::<Self, #ty>(&obj, #field_name)?
        });
        to_value_fields.push(quote! {
            (#field_name, &self.#field_ident as &dyn ::graphql_orm::graphql::input_object::InputFieldValue)
        });
        any_field = true;
    }

    if !any_field {
        return Err(syn::Error::new(
            ident.span(),
            "A GraphQL Input Object type must define one or more input fields.",
        ));
    }

    Ok(quote! {
        #item

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::graphql::input_object::GeneratedInputFields for #ident {
            const FIELDS: &'static [::graphql_orm::graphql::input_object::InputField] = &[
                #(#schema_fields),*
            ];
        }

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::InputType for #ident {
            type RawValueType = Self;

            fn type_name() -> ::std::borrow::Cow<'static, ::std::primitive::str> {
                ::std::borrow::Cow::Borrowed(#type_name)
            }

            fn create_type_info(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::string::String {
                ::graphql_orm::graphql::input_object::create_type_info::<Self>(
                    registry,
                    #type_name,
                    #type_description,
                    <Self as ::graphql_orm::graphql::input_object::GeneratedInputFields>::FIELDS,
                )
            }

            fn parse(
                value: ::std::option::Option<::graphql_orm::async_graphql::Value>,
            ) -> ::graphql_orm::async_graphql::InputValueResult<Self> {
                let obj = ::graphql_orm::graphql::input_object::expect_object::<Self>(value)?;
                ::std::result::Result::Ok(Self {
                    #(#parse_fields),*
                })
            }

            fn to_value(&self) -> ::graphql_orm::async_graphql::Value {
                ::graphql_orm::graphql::input_object::to_value(&[
                    #(#to_value_fields),*
                ])
            }

            fn federation_fields() -> ::std::option::Option<::std::string::String> {
                ::graphql_orm::graphql::input_object::federation_fields(
                    <Self as ::graphql_orm::graphql::input_object::GeneratedInputFields>::FIELDS,
                )
            }

            fn as_raw_value(&self) -> ::std::option::Option<&Self::RawValueType> {
                ::std::option::Option::Some(self)
            }
        }

        impl ::graphql_orm::async_graphql::InputObjectType for #ident {}
    })
}

fn expand_enum(tokens: TokenStream) -> syn::Result<TokenStream> {
    let mut item = syn::parse2::<ItemEnum>(tokens)?;
    if !item.generics.params.is_empty() {
        return Err(syn::Error::new(
            item.generics.span(),
            "generated GraphQL enums are not generic",
        ));
    }
    let mut type_name = None;
    let mut rename_items = None;
    for (key, value) in take_struct_graphql_args(&mut item.attrs)? {
        match key.to_string().as_str() {
            "name" => type_name = Some(value),
            "rename_items" => rename_items = Some(value),
            _ => {
                return Err(syn::Error::new(
                    key.span(),
                    "unsupported generated enum attribute",
                ));
            }
        }
    }
    let ident = item.ident.clone();
    let type_name =
        type_name.unwrap_or_else(|| async_graphql_rename(&ident.to_string(), Some("PascalCase")));
    let type_description = optional_str(rustdoc(&item.attrs)?);

    let mut items = Vec::new();
    let mut meta_items = Vec::new();
    for variant in &mut item.variants {
        if !variant.fields.is_empty() {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                "GraphQL enums may only contain unit variants",
            ));
        }
        let mut item_name = None;
        for (key, value) in take_struct_graphql_args(&mut variant.attrs)? {
            if key == "name" {
                item_name = Some(value);
            } else {
                return Err(syn::Error::new(
                    key.span(),
                    "unsupported generated enum variant attribute",
                ));
            }
        }
        let variant_ident = &variant.ident;
        let gql_item_name = item_name.unwrap_or_else(|| {
            let rust_name = syn::ext::IdentExt::unraw(variant_ident).to_string();
            let rule = rename_items.as_deref().unwrap_or("SCREAMING_SNAKE_CASE");
            async_graphql_rename(&rust_name, Some(rule))
        });
        let description = optional_str(rustdoc(&variant.attrs)?);
        items.push(quote! {
            ::graphql_orm::async_graphql::resolver_utils::EnumItem {
                name: #gql_item_name,
                value: #ident::#variant_ident,
            }
        });
        meta_items.push(quote! {
            ::graphql_orm::graphql::input_object::EnumValueMeta {
                name: #gql_item_name,
                description: #description,
            }
        });
    }

    if items.is_empty() {
        return Err(syn::Error::new(
            ident.span(),
            "A GraphQL Enum type must define one or more unique enum values.",
        ));
    }

    Ok(quote! {
        #item

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::resolver_utils::EnumType for #ident {
            fn items() -> &'static [::graphql_orm::async_graphql::resolver_utils::EnumItem<#ident>] {
                &[#(#items),*]
            }
        }

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::InputType for #ident {
            type RawValueType = Self;

            fn type_name() -> ::std::borrow::Cow<'static, ::std::primitive::str> {
                ::std::borrow::Cow::Borrowed(#type_name)
            }

            fn create_type_info(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::string::String {
                ::graphql_orm::graphql::input_object::create_enum_type_info::<Self>(
                    registry,
                    #type_name,
                    #type_description,
                    &[#(#meta_items),*],
                )
            }

            fn parse(
                value: ::std::option::Option<::graphql_orm::async_graphql::Value>,
            ) -> ::graphql_orm::async_graphql::InputValueResult<Self> {
                ::graphql_orm::async_graphql::resolver_utils::parse_enum(value.unwrap_or_default())
            }

            fn to_value(&self) -> ::graphql_orm::async_graphql::Value {
                ::graphql_orm::async_graphql::resolver_utils::enum_value(*self)
            }

            fn as_raw_value(&self) -> ::std::option::Option<&Self::RawValueType> {
                ::std::option::Option::Some(self)
            }
        }

        #[allow(clippy::all, clippy::pedantic)]
        impl ::graphql_orm::async_graphql::OutputType for #ident {
            fn type_name() -> ::std::borrow::Cow<'static, ::std::primitive::str> {
                ::std::borrow::Cow::Borrowed(#type_name)
            }

            fn create_type_info(
                registry: &mut ::graphql_orm::async_graphql::registry::Registry,
            ) -> ::std::string::String {
                <Self as ::graphql_orm::async_graphql::InputType>::create_type_info(registry)
            }

            async fn resolve(
                &self,
                _: &::graphql_orm::async_graphql::ContextSelectionSet<'_>,
                _field: &::graphql_orm::async_graphql::Positioned<
                    ::graphql_orm::async_graphql::parser::types::Field,
                >,
            ) -> ::graphql_orm::async_graphql::ServerResult<::graphql_orm::async_graphql::Value> {
                ::std::result::Result::Ok(
                    ::graphql_orm::async_graphql::resolver_utils::enum_value(*self),
                )
            }
        }

        impl ::std::convert::From<#ident> for ::graphql_orm::async_graphql::Value {
            fn from(value: #ident) -> ::graphql_orm::async_graphql::Value {
                ::graphql_orm::async_graphql::resolver_utils::enum_value(value)
            }
        }
    })
}

fn take_struct_graphql_args(attrs: &mut Vec<Attribute>) -> syn::Result<Vec<(syn::Ident, String)>> {
    let mut args = Vec::new();
    let mut error = None;
    attrs.retain(|attr| {
        if !attr.path().is_ident("graphql") {
            return true;
        }
        let parsed = attr.parse_nested_meta(|meta| {
            let key = meta
                .path
                .get_ident()
                .cloned()
                .ok_or_else(|| meta.error("unsupported generated graphql attribute"))?;
            let value: LitStr = meta.value()?.parse()?;
            args.push((key, value.value()));
            Ok(())
        });
        if let Err(parse_error) = parsed {
            error.get_or_insert(parse_error);
        }
        false
    });
    match error {
        Some(error) => Err(error),
        None => Ok(args),
    }
}

fn take_field_graphql_args(attrs: &mut Vec<Attribute>) -> syn::Result<Vec<FieldAttr>> {
    let mut args = Vec::new();
    let mut error = None;
    attrs.retain(|attr| {
        if !attr.path().is_ident("graphql") {
            return true;
        }
        let parsed = attr.parse_nested_meta(|meta| {
            let key = meta
                .path
                .get_ident()
                .cloned()
                .ok_or_else(|| meta.error("unsupported generated input field attribute"))?;
            match key.to_string().as_str() {
                "name" => {
                    let value: LitStr = meta.value()?.parse()?;
                    args.push(FieldAttr::Name(value.value()));
                }
                "skip" | "skip_input" => {
                    args.push(FieldAttr::Skip);
                }
                _ => {
                    return Err(meta.error("unsupported generated input field attribute"));
                }
            }
            Ok(())
        });
        if let Err(parse_error) = parsed {
            error.get_or_insert(parse_error);
        }
        false
    });
    match error {
        Some(error) => Err(error),
        None => Ok(args),
    }
}

fn rustdoc(attrs: &[Attribute]) -> syn::Result<Option<String>> {
    let mut combined = String::new();
    for attr in attrs {
        if let Meta::NameValue(name_value) = &attr.meta
            && name_value.path.is_ident("doc")
        {
            match &name_value.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(doc), ..
                }) => {
                    combined.push('\n');
                    combined.push_str(doc.value().trim());
                }
                other => {
                    return Err(syn::Error::new(
                        other.span(),
                        "generated input docs must be literals",
                    ));
                }
            }
        }
    }
    let trimmed = combined.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

fn optional_str(value: Option<String>) -> TokenStream {
    match value {
        Some(value) => quote! { ::std::option::Option::Some(#value) },
        None => quote! { ::std::option::Option::None },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_emits_input_object_with_skip_and_rename() {
        let output = input_object(quote! {
            /// Filter input.
            #[derive(Default, Clone, Debug)]
            #[graphql(name = "ItemWhereInput", rename_fields = "camelCase")]
            pub struct ItemWhereInput {
                #[graphql(name = "displayName")]
                pub name: Option<String>,
                #[graphql(skip)]
                pub __gom_internal: Option<i64>,
                /// Logical AND.
                pub and: Option<Vec<ItemWhereInput>>,
            }
        })
        .to_string();
        assert!(!output.contains("InputObject]"));
        assert!(
            output.contains("impl :: graphql_orm :: async_graphql :: InputType for ItemWhereInput")
        );
        assert!(output.contains(
            "impl :: graphql_orm :: async_graphql :: InputObjectType for ItemWhereInput"
        ));
        assert!(output.contains("\"displayName\""));
        assert!(output.contains("\"and\""));
        assert!(output.contains("__gom_internal : :: std :: default :: Default :: default ()"));
        assert!(!output.contains("\"__gom_internal\""));
    }

    #[test]
    fn hand_emits_graphql_enum() {
        let output = graphql_enum(quote! {
            /// Closed public fields.
            #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
            #[graphql(name = "ItemAggregateField", rename_items = "camelCase")]
            pub enum ItemAggregateField {
                Id,
                #[graphql(name = "displayName")]
                Name,
            }
        })
        .to_string();
        assert!(output.contains("EnumType for ItemAggregateField"));
        assert!(output.contains("InputType for ItemAggregateField"));
        assert!(output.contains("OutputType for ItemAggregateField"));
        assert!(output.contains("\"id\""));
        assert!(output.contains("\"displayName\""));
    }
}
