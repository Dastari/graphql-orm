use crate::entity::{
    is_option_type, is_vec_type, parse_entity_metadata, resolver_auth_mode_tokens,
    type_path_last_ident,
};
use quote::quote;
use std::collections::HashMap;
use syn::DeriveInput;

#[derive(Clone)]
pub(super) enum FixedOperationAuthorization {
    AllScopes(Vec<syn::LitStr>),
    AnyScopes(Vec<Vec<syn::LitStr>>),
    AllScopeTemplates(Vec<syn::LitStr>),
    AnyScopeTemplates(Vec<Vec<syn::LitStr>>),
}

impl FixedOperationAuthorization {
    pub(super) fn requirement_tokens(&self) -> proc_macro2::TokenStream {
        match self {
            Self::AllScopes(scopes) | Self::AllScopeTemplates(scopes) => quote! {
                ::graphql_orm::graphql::orm::GraphqlAuthorizationRequirement::AllScopes {
                    scopes: ::std::vec![#(::std::string::ToString::to_string(#scopes)),*],
                }
            },
            Self::AnyScopes(alternatives) | Self::AnyScopeTemplates(alternatives) => {
                let alternatives = alternatives.iter().map(|alternative| {
                    quote! {
                        ::graphql_orm::graphql::orm::GraphqlAuthorizationScopeSet {
                            scopes: ::std::vec![#(::std::string::ToString::to_string(#alternative)),*],
                        }
                    }
                });
                quote! {
                    ::graphql_orm::graphql::orm::GraphqlAuthorizationRequirement::AnyScopes {
                        alternatives: ::std::vec![#(#alternatives),*],
                    }
                }
            }
        }
    }

    fn enforcement_tokens(&self) -> proc_macro2::TokenStream {
        let alternatives = match self {
            Self::AllScopes(scopes) => vec![quote! { &[#(#scopes),*] }],
            Self::AnyScopes(alternatives) => alternatives
                .iter()
                .map(|alternative| quote! { &[#(#alternative),*] })
                .collect(),
            Self::AllScopeTemplates(_) | Self::AnyScopeTemplates(_) => return quote! {},
        };
        quote! {
            let _scope_subject = ::graphql_orm::graphql::auth::enforce_resolver_scopes(
                ctx,
                &[#(#alternatives),*],
            )?;
        }
    }

    pub(super) fn requires_scopes_tokens(&self) -> proc_macro2::TokenStream {
        let alternatives: Vec<&[syn::LitStr]> = match self {
            Self::AllScopes(scopes) => vec![scopes],
            Self::AnyScopes(alternatives) => alternatives.iter().map(Vec::as_slice).collect(),
            Self::AllScopeTemplates(_) | Self::AnyScopeTemplates(_) => return quote! {},
        };
        let alternatives = alternatives.into_iter().map(|alternative| {
            let scopes = alternative
                .iter()
                .map(syn::LitStr::value)
                .collect::<Vec<_>>()
                .join(" ");
            let scopes = syn::LitStr::new(&scopes, alternative[0].span());
            quote! { requires_scopes = #scopes, }
        });
        quote! { #(#alternatives)* }
    }

    pub(super) fn federation_requires_scopes_directive_tokens(&self) -> proc_macro2::TokenStream {
        let alternatives: Vec<&[syn::LitStr]> = match self {
            Self::AllScopes(scopes) => vec![scopes],
            Self::AnyScopes(alternatives) => alternatives.iter().map(Vec::as_slice).collect(),
            Self::AllScopeTemplates(_) | Self::AnyScopeTemplates(_) => return quote! {},
        };
        let alternatives = alternatives.into_iter().map(|alternative| {
            quote! {
                ::std::vec![#(::std::string::ToString::to_string(#alternative)),*]
            }
        });
        quote! {
            directive = ::graphql_orm::graphql::federation::federation_requires_scopes::apply(
                ::std::vec![#(#alternatives),*]
            ),
        }
    }

    pub(super) fn template_alternatives(&self) -> Option<Vec<&[syn::LitStr]>> {
        match self {
            Self::AllScopeTemplates(scopes) => Some(vec![scopes]),
            Self::AnyScopeTemplates(alternatives) => {
                Some(alternatives.iter().map(Vec::as_slice).collect())
            }
            Self::AllScopes(_) | Self::AnyScopes(_) => None,
        }
    }
}

fn parse_fixed_scope_array(expr: &syn::Expr, description: &str) -> syn::Result<Vec<syn::LitStr>> {
    let syn::Expr::Array(array) = expr else {
        return Err(syn::Error::new_spanned(
            expr,
            format!("operation_authorization {description} must be an array of string literals"),
        ));
    };

    array
        .elems
        .iter()
        .map(|element| match element {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(scope),
                ..
            }) => Ok(scope.clone()),
            _ => Err(syn::Error::new_spanned(
                element,
                format!("operation_authorization {description} must contain only string literals"),
            )),
        })
        .collect()
}

fn validate_fixed_scope(scope: &syn::LitStr) -> syn::Result<()> {
    let value = scope.value();
    if value.is_empty() {
        return Err(syn::Error::new_spanned(
            scope,
            "operation_authorization scope strings must not be empty",
        ));
    }
    if value
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(syn::Error::new_spanned(
            scope,
            "operation_authorization scope strings must not contain whitespace or control characters",
        ));
    }
    if value.contains('{') || value.contains('}') {
        return Err(syn::Error::new_spanned(
            scope,
            "operation_authorization scope strings must not contain braces",
        ));
    }
    Ok(())
}

fn scope_template_references(scope: &syn::LitStr) -> syn::Result<Vec<String>> {
    let value = scope.value();
    if value.is_empty() {
        return Err(syn::Error::new_spanned(
            scope,
            "operation_authorization scope templates must not be empty",
        ));
    }
    if value
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(syn::Error::new_spanned(
            scope,
            "operation_authorization scope templates must not contain whitespace or control characters",
        ));
    }

    let mut references = Vec::new();
    let mut remaining = value.as_str();
    while let Some(start) = remaining.find(['{', '}']) {
        if remaining.as_bytes()[start] == b'}' {
            return Err(syn::Error::new_spanned(
                scope,
                "operation_authorization scope templates must contain balanced `{argument}` placeholders",
            ));
        }
        let after_start = &remaining[start + 1..];
        let Some(end) = after_start.find('}') else {
            return Err(syn::Error::new_spanned(
                scope,
                "operation_authorization scope templates must contain balanced `{argument}` placeholders",
            ));
        };
        let argument = &after_start[..end];
        let valid_name = argument
            .bytes()
            .enumerate()
            .all(|(index, byte)| match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'_' => true,
                b'0'..=b'9' => index > 0,
                _ => false,
            });
        if argument.is_empty() || argument.contains('{') || !valid_name {
            return Err(syn::Error::new_spanned(
                scope,
                "operation_authorization scope template placeholders must be GraphQL argument names",
            ));
        }
        references.push(argument.to_string());
        remaining = &after_start[end + 1..];
    }
    Ok(references)
}

/// Read categories whose requirements guard relation traversal when the
/// category a traversal maps to (`list` or `single_read`) is not declared.
pub(super) const TRAVERSAL_READ_CATEGORIES: &[&str] = &[
    "list",
    "single_read",
    "keyset_list",
    "search",
    "subscription",
];

/// Emit the entity's relation traversal requirement.
///
/// Relation traversal into an entity needs the same auth mode and fixed
/// operation scopes as the corresponding root read: `list` for to-many and
/// `single_read` for to-one traversal. When that category is not declared but
/// another read category is, every declared read category's requirement
/// applies. Scope templates bind root arguments that a traversal does not
/// have, so they refuse it. After scopes, traversal checks assurance on
/// every generated query root of the target. `GraphQLEntity` and
/// `RepositoryEntity` emit this so every relation target carries it. A
/// malformed declaration, which `GraphQLOperations` reports, refuses every
/// traversal rather than adding a second diagnostic here.
pub(crate) fn relation_traversal_authorization_tokens(
    input: &DeriveInput,
) -> proc_macro2::TokenStream {
    let struct_name = &input.ident;
    let requirement = (|| -> syn::Result<proc_macro2::TokenStream> {
        let entity_meta = parse_entity_metadata(&input.attrs)?;
        let resolver_auth_mode =
            resolver_auth_mode_tokens(entity_meta.auth.as_deref(), struct_name.span())?;
        let operation_authorizations = parse_operation_authorizations(&input.attrs)?;
        let refuse = quote! {
            return ::std::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::forbidden().into_graphql_error());
        };
        let enforce = |authorization: &FixedOperationAuthorization| {
            if authorization.template_alternatives().is_some() {
                refuse.clone()
            } else {
                authorization.enforcement_tokens()
            }
        };
        // When the mapped category is not declared but other read categories
        // are, fail closed: require every declared read category's
        // requirement, so a narrower query shape cannot be bypassed.
        let declared_reads = TRAVERSAL_READ_CATEGORIES
            .iter()
            .filter_map(|category| operation_authorizations.get(*category))
            .map(&enforce)
            .collect::<Vec<_>>();
        let scope = |category: &str| match operation_authorizations.get(category) {
            Some(authorization) => enforce(authorization),
            None => quote! { #(#declared_reads)* },
        };
        let list_scope = scope("list");
        let single_scope = scope("single_read");
        let assurance = (!crate::entity::has_repository_entity_attribute(&input.attrs)).then(|| {
            quote! {
                // GraphQLOperations provides the names of its enabled query
                // roots. A target without that derive has no generated roots.
                #[allow(dead_code)]
                trait QueryRootsFallback {
                    const __GOM_QUERY_ROOT_FIELDS: &'static [&'static str] = &[];
                }
                impl<T> QueryRootsFallback for T {}
                for &field_name in Self::__GOM_QUERY_ROOT_FIELDS {
                    ::graphql_orm::graphql::assurance::enforce_operation_assurance(
                        ctx,
                        ::graphql_orm::graphql::orm::GraphqlOperationKind::Query,
                        field_name,
                    )?;
                }
            }
        });
        Ok(quote! {
            let _auth_subject = ::graphql_orm::graphql::auth::enforce_resolver_auth(ctx, #resolver_auth_mode)?;
            if multiple {
                #list_scope
            } else {
                #single_scope
            }
            #assurance
            ::std::result::Result::Ok(())
        })
    })()
    .unwrap_or_else(|_| {
        quote! {
            let _ = (ctx, multiple);
            ::std::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::forbidden().into_graphql_error())
        }
    });
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    quote! {
        impl #impl_generics ::graphql_orm::graphql::orm::RelationTraversalAuthorization
            for #struct_name #type_generics #where_clause
        {
            #[allow(unreachable_code)]
            fn authorize_relation_traversal(
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                multiple: bool,
            ) -> ::graphql_orm::async_graphql::Result<()> {
                #requirement
            }
        }
    }
}

pub(super) fn parse_operation_authorizations(
    attrs: &[syn::Attribute],
) -> syn::Result<HashMap<String, FixedOperationAuthorization>> {
    Ok(parse_operation_authorizations_with_spans(attrs)?.0)
}

pub(super) fn parse_operation_authorizations_with_spans(
    attrs: &[syn::Attribute],
) -> syn::Result<(
    HashMap<String, FixedOperationAuthorization>,
    HashMap<String, proc_macro2::Span>,
)> {
    let mut authorizations = HashMap::new();
    let mut category_spans = HashMap::new();

    for attr in attrs {
        if !attr.path().is_ident("graphql_orm") {
            continue;
        }
        let syn::Meta::List(list) = &attr.meta else {
            continue;
        };
        let nested = list.parse_args_with(
            syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
        )?;

        for meta in nested {
            if !meta.path().is_ident("operation_authorization") {
                continue;
            }
            let syn::Meta::List(operation_authorization) = meta else {
                return Err(syn::Error::new_spanned(
                    meta,
                    "operation_authorization must be declared as operation_authorization(...)",
                ));
            };

            let options = operation_authorization.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )?;
            let mut categories = None;
            let mut all_scopes = None;
            let mut any_scopes = None;
            let mut all_scope_templates = None;
            let mut any_scope_templates = None;

            for option in options {
                let option_name = option
                    .path()
                    .get_ident()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "<unknown>".to_string());
                let syn::Meta::NameValue(name_value) = option else {
                    return Err(syn::Error::new_spanned(
                        option,
                        format!("unsupported operation_authorization option `{option_name}`"),
                    ));
                };
                match option_name.as_str() {
                    "categories" => {
                        if categories.is_some() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization categories may only be declared once",
                            ));
                        }
                        categories =
                            Some(parse_fixed_scope_array(&name_value.value, "categories")?);
                    }
                    "all_scopes" => {
                        if all_scopes.is_some() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization all_scopes may only be declared once",
                            ));
                        }
                        let scopes = parse_fixed_scope_array(&name_value.value, "all_scopes")?;
                        if scopes.is_empty() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization all_scopes must not be empty",
                            ));
                        }
                        for scope in &scopes {
                            validate_fixed_scope(scope)?;
                        }
                        all_scopes = Some(scopes);
                    }
                    "any_scopes" => {
                        if any_scopes.is_some() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization any_scopes may only be declared once",
                            ));
                        }
                        let syn::Expr::Array(alternatives) = &name_value.value else {
                            return Err(syn::Error::new_spanned(
                                name_value.value,
                                "operation_authorization any_scopes must be an array of nonempty scope arrays",
                            ));
                        };
                        let alternatives = alternatives
                            .elems
                            .iter()
                            .map(|alternative| {
                                let scopes = parse_fixed_scope_array(
                                    alternative,
                                    "any_scopes alternatives",
                                )?;
                                if scopes.is_empty() {
                                    return Err(syn::Error::new_spanned(
                                        alternative,
                                        "operation_authorization any_scopes alternatives must not be empty",
                                    ));
                                }
                                for scope in &scopes {
                                    validate_fixed_scope(scope)?;
                                }
                                Ok(scopes)
                            })
                            .collect::<syn::Result<Vec<_>>>()?;
                        if alternatives.is_empty() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization any_scopes must contain at least one nonempty alternative",
                            ));
                        }
                        any_scopes = Some(alternatives);
                    }
                    "all_scope_templates" => {
                        if all_scope_templates.is_some() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization all_scope_templates may only be declared once",
                            ));
                        }
                        let templates =
                            parse_fixed_scope_array(&name_value.value, "all_scope_templates")?;
                        if templates.is_empty() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization all_scope_templates must not be empty",
                            ));
                        }
                        for template in &templates {
                            scope_template_references(template)?;
                        }
                        all_scope_templates = Some(templates);
                    }
                    "any_scope_templates" => {
                        if any_scope_templates.is_some() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization any_scope_templates may only be declared once",
                            ));
                        }
                        let syn::Expr::Array(alternatives) = &name_value.value else {
                            return Err(syn::Error::new_spanned(
                                name_value.value,
                                "operation_authorization any_scope_templates must be an array of nonempty template arrays",
                            ));
                        };
                        let alternatives = alternatives
                            .elems
                            .iter()
                            .map(|alternative| {
                                let templates = parse_fixed_scope_array(
                                    alternative,
                                    "any_scope_templates alternatives",
                                )?;
                                if templates.is_empty() {
                                    return Err(syn::Error::new_spanned(
                                        alternative,
                                        "operation_authorization any_scope_templates alternatives must not be empty",
                                    ));
                                }
                                for template in &templates {
                                    scope_template_references(template)?;
                                }
                                Ok(templates)
                            })
                            .collect::<syn::Result<Vec<_>>>()?;
                        if alternatives.is_empty() {
                            return Err(syn::Error::new_spanned(
                                name_value,
                                "operation_authorization any_scope_templates must contain at least one nonempty alternative",
                            ));
                        }
                        any_scope_templates = Some(alternatives);
                    }
                    _ => {
                        return Err(syn::Error::new_spanned(
                            name_value,
                            format!("unsupported operation_authorization option `{option_name}`"),
                        ));
                    }
                }
            }

            let categories = categories.ok_or_else(|| {
                syn::Error::new_spanned(
                    &operation_authorization,
                    "operation_authorization requires a nonempty categories array",
                )
            })?;
            if categories.is_empty() {
                return Err(syn::Error::new_spanned(
                    &operation_authorization,
                    "operation_authorization categories must not be empty",
                ));
            }
            let authorization = match (
                all_scopes,
                any_scopes,
                all_scope_templates,
                any_scope_templates,
            ) {
                (Some(scopes), None, None, None) => FixedOperationAuthorization::AllScopes(scopes),
                (None, Some(alternatives), None, None) => {
                    FixedOperationAuthorization::AnyScopes(alternatives)
                }
                (None, None, Some(templates), None) => {
                    FixedOperationAuthorization::AllScopeTemplates(templates)
                }
                (None, None, None, Some(alternatives)) => {
                    FixedOperationAuthorization::AnyScopeTemplates(alternatives)
                }
                (None, None, None, None) => {
                    return Err(syn::Error::new_spanned(
                        &operation_authorization,
                        "operation_authorization requires one scope or scope-template mode",
                    ));
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        &operation_authorization,
                        "operation_authorization must declare exactly one of all_scopes, any_scopes, all_scope_templates, or any_scope_templates",
                    ));
                }
            };

            for category in categories {
                let category_value = category.value();
                if !matches!(
                    category_value.as_str(),
                    "create"
                        | "delete"
                        | "delete_many"
                        | "keyset_list"
                        | "list"
                        | "search"
                        | "single_read"
                        | "subscription"
                        | "update"
                        | "update_many"
                        | "upsert"
                ) {
                    return Err(syn::Error::new_spanned(
                        category,
                        "unsupported operation authorization category; expected a generated GraphQL operation category",
                    ));
                }
                let category_span = category.span();
                if authorizations
                    .insert(category_value.clone(), authorization.clone())
                    .is_some()
                {
                    return Err(syn::Error::new_spanned(
                        category,
                        format!("duplicate operation authorization category `{category_value}`"),
                    ));
                }
                category_spans.insert(category_value, category_span);
            }
        }
    }

    Ok((authorizations, category_spans))
}

#[derive(Clone)]
pub(super) struct ScopeTemplateArgumentSpec {
    graphql_name: String,
    rust_ident: Option<syn::Ident>,
    rust_type: Option<syn::Type>,
}

impl ScopeTemplateArgumentSpec {
    pub(super) fn scalar(
        graphql_name: impl Into<String>,
        rust_ident: syn::Ident,
        rust_type: syn::Type,
    ) -> Self {
        Self {
            graphql_name: graphql_name.into(),
            rust_ident: Some(rust_ident),
            rust_type: Some(rust_type),
        }
    }

    pub(super) fn complex(graphql_name: impl Into<String>) -> Self {
        Self {
            graphql_name: graphql_name.into(),
            rust_ident: None,
            rust_type: None,
        }
    }
}

fn is_supported_scope_template_scalar(ty: &syn::Type) -> bool {
    if is_option_type(ty) || is_vec_type(ty) {
        return false;
    }
    type_path_last_ident(ty).is_some_and(|ident| {
        matches!(
            ident.to_string().as_str(),
            "String"
                | "Uuid"
                | "bool"
                | "f32"
                | "f64"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "usize"
        )
    })
}

pub(super) fn scope_enforcement_tokens(
    category: &str,
    authorization: Option<&FixedOperationAuthorization>,
    arguments: &[ScopeTemplateArgumentSpec],
) -> syn::Result<proc_macro2::TokenStream> {
    let Some(authorization) = authorization else {
        return Ok(quote! {});
    };
    let Some(alternatives) = authorization.template_alternatives() else {
        return Ok(authorization.enforcement_tokens());
    };

    let mut referenced_arguments: Vec<&ScopeTemplateArgumentSpec> = Vec::new();
    for template in alternatives.iter().flat_map(|alternative| *alternative) {
        for reference in scope_template_references(template)? {
            let Some(argument) = arguments
                .iter()
                .find(|argument| argument.graphql_name == reference)
            else {
                return Err(syn::Error::new_spanned(
                    template,
                    format!(
                        "operation authorization category `{category}` scope template references unknown GraphQL argument `{reference}`"
                    ),
                ));
            };
            let Some(rust_type) = argument.rust_type.as_ref() else {
                return Err(syn::Error::new_spanned(
                    template,
                    format!(
                        "operation authorization category `{category}` scope template argument `{reference}` is a complex input; only non-null scalar arguments are supported"
                    ),
                ));
            };
            if !is_supported_scope_template_scalar(rust_type) {
                return Err(syn::Error::new_spanned(
                    rust_type,
                    format!(
                        "operation authorization category `{category}` scope template argument `{reference}` must be String, UUID, Boolean, integer, or float"
                    ),
                ));
            }
            if !referenced_arguments
                .iter()
                .any(|existing| existing.graphql_name == argument.graphql_name)
            {
                referenced_arguments.push(argument);
            }
        }
    }

    let value_bindings = referenced_arguments
        .iter()
        .enumerate()
        .map(|(index, argument)| {
            let value_ident = quote::format_ident!("__gom_scope_argument_{index}");
            let rust_ident = argument
                .rust_ident
                .as_ref()
                // The scalar constructor supplies both a Rust type and an identifier.
                .expect("scalar template arguments have Rust identifiers");
            quote! {
                let #value_ident = ::std::string::ToString::to_string(&#rust_ident);
            }
        })
        .collect::<Vec<_>>();
    let argument_values = referenced_arguments
        .iter()
        .enumerate()
        .map(|(index, argument)| {
            let value_ident = quote::format_ident!("__gom_scope_argument_{index}");
            let graphql_name = &argument.graphql_name;
            quote! { (#graphql_name, #value_ident.as_str()) }
        })
        .collect::<Vec<_>>();
    let alternatives = alternatives.into_iter().map(|alternative| {
        quote! { &[#(#alternative),*] }
    });

    Ok(quote! {
        #(#value_bindings)*
        let _scope_subject =
            ::graphql_orm::graphql::auth::enforce_resolver_scope_templates(
                ctx,
                &[#(#alternatives),*],
                &[#(#argument_values),*],
            )?;
    })
}

/// The scope requirement of a generated write as the runtime write pipeline
/// takes it: the entity's `GeneratedWriteScopes`, and the request's values of
/// the scalar arguments its templates name. `scope_enforcement_tokens`
/// validates the same declaration.
pub(super) fn write_scope_tokens(
    authorization: Option<&FixedOperationAuthorization>,
    arguments: &[ScopeTemplateArgumentSpec],
) -> syn::Result<(proc_macro2::TokenStream, proc_macro2::TokenStream)> {
    let no_arguments = quote! { &[] };
    let alternatives = |alternatives: Vec<&[syn::LitStr]>| {
        let alternatives = alternatives
            .into_iter()
            .map(|alternative| quote! { &[#(#alternative),*] });
        quote! { &[#(#alternatives),*] }
    };
    let Some(authorization) = authorization else {
        return Ok((
            quote! { ::graphql_orm::graphql::orm::GeneratedWriteScopes::None },
            no_arguments,
        ));
    };
    let Some(templates) = authorization.template_alternatives() else {
        let scopes = alternatives(match authorization {
            FixedOperationAuthorization::AllScopes(scopes) => vec![scopes],
            FixedOperationAuthorization::AnyScopes(alternatives) => {
                alternatives.iter().map(Vec::as_slice).collect()
            }
            FixedOperationAuthorization::AllScopeTemplates(_)
            | FixedOperationAuthorization::AnyScopeTemplates(_) => {
                // template_alternatives returns Some for both template variants.
                unreachable!("templates are handled above")
            }
        });
        return Ok((
            quote! { ::graphql_orm::graphql::orm::GeneratedWriteScopes::Fixed(#scopes) },
            no_arguments,
        ));
    };
    let mut values = Vec::new();
    let mut referenced: Vec<String> = Vec::new();
    for template in templates.iter().flat_map(|alternative| *alternative) {
        for reference in scope_template_references(template)? {
            if referenced.contains(&reference) {
                continue;
            }
            let Some(rust_ident) = arguments
                .iter()
                .find(|argument| argument.graphql_name == reference)
                .and_then(|argument| argument.rust_ident.as_ref())
            else {
                return Err(syn::Error::new_spanned(
                    template,
                    format!("scope template references unknown scalar argument `{reference}`"),
                ));
            };
            values.push(quote! {
                (#reference, ::std::string::ToString::to_string(&#rust_ident).as_str())
            });
            referenced.push(reference);
        }
    }
    let templates = alternatives(templates);
    Ok((
        quote! { ::graphql_orm::graphql::orm::GeneratedWriteScopes::Templates(#templates) },
        quote! { &[#(#values),*] },
    ))
}
