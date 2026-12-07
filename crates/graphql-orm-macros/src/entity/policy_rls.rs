use super::field_attrs::parse_field_metadata;
use super::metadata::{RlsMetadata, RlsOperationMetadata};
use quote::quote;
use syn::Field;
use syn::spanned::Spanned;

pub(super) fn parse_rls_metadata(attr: &syn::Attribute) -> syn::Result<RlsMetadata> {
    let mut rls = RlsMetadata {
        force: true,
        ..RlsMetadata::default()
    };

    if matches!(&attr.meta, syn::Meta::Path(_)) {
        return Ok(rls);
    }

    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("force") {
            let value = meta.value()?;
            let lit: syn::LitBool = value.parse()?;
            rls.force = lit.value;
            return Ok(());
        }

        let target = if meta.path.is_ident("select") {
            &mut rls.select
        } else if meta.path.is_ident("insert") {
            &mut rls.insert
        } else if meta.path.is_ident("update") {
            &mut rls.update
        } else if meta.path.is_ident("delete") {
            &mut rls.delete
        } else {
            return Err(syn::Error::new(
                meta.path.span(),
                "unsupported graphql_rls option; expected force, select, insert, update, or delete",
            ));
        };

        if target.is_some() {
            return Err(syn::Error::new(
                meta.path.span(),
                "graphql_rls operation may only be declared once",
            ));
        }

        let mut operation = RlsOperationMetadata::default();
        meta.parse_nested_meta(|op| {
            let value = op.value()?;
            let lit: syn::LitStr = value.parse()?;
            if op.path.is_ident("predicate") {
                operation.predicate = Some(lit.value());
            } else if op.path.is_ident("scope") {
                operation.scope = Some(lit.value());
            } else if op.path.is_ident("tenant") {
                operation.tenant_column = Some(lit.value());
                operation.tenant_span = Some(lit.span());
            } else if op.path.is_ident("owner") {
                operation.owner_column = Some(lit.value());
                operation.owner_span = Some(lit.span());
            } else {
                return Err(syn::Error::new(
                    op.path.span(),
                    "unsupported graphql_rls operation option; expected predicate, scope, tenant, or owner",
                ));
            }
            Ok(())
        })?;

        if operation.predicate.is_some()
            && (operation.scope.is_some()
                || operation.tenant_column.is_some()
                || operation.owner_column.is_some())
        {
            return Err(syn::Error::new(
                meta.path.span(),
                "graphql_rls predicate cannot be combined with scope, tenant, or owner on the same operation",
            ));
        }

        *target = Some(operation);
        Ok(())
    })?;

    Ok(rls)
}

pub(crate) fn validate_schema_policy(value: &str, span: proc_macro2::Span) -> syn::Result<()> {
    match value {
        "external_read_only" | "external_writable" | "validate_only" | "plan_only" | "managed" => {
            Ok(())
        }
        _ => Err(syn::Error::new(
            span,
            "schema_policy must be one of \"external_read_only\", \"external_writable\", \"validate_only\", \"plan_only\", or \"managed\"",
        )),
    }
}

pub(crate) fn schema_policy_tokens(policy: Option<&str>) -> proc_macro2::TokenStream {
    match policy {
        Some("external_read_only") => {
            quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::SchemaPolicy::ExternalReadOnly) }
        }
        Some("external_writable") => {
            quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::SchemaPolicy::ExternalWritable) }
        }
        Some("validate_only") => {
            quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::SchemaPolicy::ValidateOnly) }
        }
        Some("plan_only") => {
            quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::SchemaPolicy::PlanOnly) }
        }
        Some("managed") => {
            quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::SchemaPolicy::Managed) }
        }
        _ => quote! { ::core::option::Option::None },
    }
}

pub(crate) fn validate_resolver_auth_mode(value: &str, span: proc_macro2::Span) -> syn::Result<()> {
    match value {
        "required" | "optional" | "none" => Ok(()),
        _ => Err(syn::Error::new(
            span,
            "auth must be one of \"required\", \"optional\", or \"none\"",
        )),
    }
}

pub(crate) fn resolver_auth_mode_tokens(
    auth: Option<&str>,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    match auth {
        Some("required") => Ok(quote! {
            ::std::option::Option::Some(::graphql_orm::graphql::auth::ResolverAuthMode::Required)
        }),
        Some("optional") => Ok(quote! {
            ::std::option::Option::Some(::graphql_orm::graphql::auth::ResolverAuthMode::Optional)
        }),
        Some("none") => Ok(quote! {
            ::std::option::Option::Some(::graphql_orm::graphql::auth::ResolverAuthMode::None)
        }),
        None => Ok(quote! { ::std::option::Option::None }),
        Some(value) => Err(syn::Error::new(
            span,
            format!(
                "unsupported auth mode `{value}`; expected \"required\", \"optional\", or \"none\""
            ),
        )),
    }
}

pub(crate) fn resolver_auth_mode_value_tokens(
    auth: &str,
    span: proc_macro2::Span,
) -> syn::Result<proc_macro2::TokenStream> {
    match auth {
        "required" => Ok(quote! {
            ::graphql_orm::graphql::auth::ResolverAuthMode::Required
        }),
        "optional" => Ok(quote! {
            ::graphql_orm::graphql::auth::ResolverAuthMode::Optional
        }),
        "none" => Ok(quote! {
            ::graphql_orm::graphql::auth::ResolverAuthMode::None
        }),
        value => Err(syn::Error::new(
            span,
            format!(
                "unsupported auth mode `{value}`; expected \"required\", \"optional\", or \"none\""
            ),
        )),
    }
}

pub(super) fn option_lit_tokens(
    value: Option<&str>,
    span: proc_macro2::Span,
) -> proc_macro2::TokenStream {
    value
        .map(|value| {
            let lit = syn::LitStr::new(value, span);
            quote! { ::core::option::Option::Some(#lit) }
        })
        .unwrap_or_else(|| quote! { ::core::option::Option::None })
}

/// Require every `tenant` and `owner` of `#[graphql_rls]` to name a stored
/// column of the entity, so generated policies compare a real column.
pub(super) fn validate_rls_columns<'a>(
    rls: &RlsMetadata,
    fields: impl IntoIterator<Item = &'a Field>,
) -> syn::Result<()> {
    let mut columns = Vec::new();
    for field in fields {
        let meta = parse_field_metadata(field)?;
        if meta.is_relation || meta.skip_db {
            continue;
        }
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        columns.push(meta.db_column.clone().unwrap_or_else(|| ident.to_string()));
    }
    for operation in [&rls.select, &rls.insert, &rls.update, &rls.delete]
        .into_iter()
        .flatten()
    {
        for (option, column, span) in [
            ("tenant", &operation.tenant_column, operation.tenant_span),
            ("owner", &operation.owner_column, operation.owner_span),
        ] {
            let (Some(column), Some(span)) = (column, span) else {
                continue;
            };
            if !columns.iter().any(|candidate| candidate == column) {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "graphql_rls {option} = \"{column}\" must name a stored column of this entity; expected one of: {}",
                        columns.join(", ")
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn rls_operation_policy_tokens(
    operation: proc_macro2::TokenStream,
    policy: &RlsOperationMetadata,
    span: proc_macro2::Span,
) -> proc_macro2::TokenStream {
    if let Some(predicate) = policy.predicate.as_deref() {
        let lit = syn::LitStr::new(predicate, span);
        return quote! {
            ::graphql_orm::graphql::orm::RlsOperationPolicy::custom(#operation, #lit)
        };
    }

    let scope = option_lit_tokens(policy.scope.as_deref(), span);
    let tenant = option_lit_tokens(policy.tenant_column.as_deref(), span);
    let owner = option_lit_tokens(policy.owner_column.as_deref(), span);
    quote! {
        ::graphql_orm::graphql::orm::RlsOperationPolicy::generated(
            #operation,
            #scope,
            #tenant,
            #owner,
        )
    }
}

pub(super) fn rls_impl_tokens(
    struct_name: &syn::Ident,
    entity_name_lit: &str,
    table_name: &str,
    rls: Option<&RlsMetadata>,
    retention_purge: bool,
) -> proc_macro2::TokenStream {
    let Some(rls) = rls else {
        return quote! {
            impl ::graphql_orm::graphql::orm::DatabaseRls for #struct_name {}
        };
    };

    let span = struct_name.span();
    let entity_name = syn::LitStr::new(entity_name_lit, span);
    let table_name = syn::LitStr::new(table_name, span);
    let force = rls.force;
    let mut policies = Vec::new();
    for (operation, policy) in [
        (
            quote! { ::graphql_orm::graphql::orm::RlsOperation::Select },
            rls.select.as_ref(),
        ),
        (
            quote! { ::graphql_orm::graphql::orm::RlsOperation::Insert },
            rls.insert.as_ref(),
        ),
        (
            quote! { ::graphql_orm::graphql::orm::RlsOperation::Update },
            rls.update.as_ref(),
        ),
        (
            quote! { ::graphql_orm::graphql::orm::RlsOperation::Delete },
            rls.delete.as_ref(),
        ),
    ] {
        if let Some(policy) = policy {
            policies.push(rls_operation_policy_tokens(operation, policy, span));
        }
    }
    if retention_purge {
        let raw = table_name.value();
        let literal = if raw.contains('\\') {
            format!("E'{}'", raw.replace('\\', "\\\\").replace('\'', "''"))
        } else {
            format!("'{}'", raw.replace('\'', "''"))
        };
        let predicate = syn::LitStr::new(
            &format!("current_setting('graphql_orm.retention_entity', true) = {literal}"),
            span,
        );
        policies.push(quote! {
            ::graphql_orm::graphql::orm::RlsOperationPolicy::custom(
                ::graphql_orm::graphql::orm::RlsOperation::Delete,
                #predicate,
            )
        });
    }

    quote! {
        impl ::graphql_orm::graphql::orm::DatabaseRls for #struct_name {
            fn rls_metadata() -> ::core::option::Option<&'static ::graphql_orm::graphql::orm::RlsEntityMetadata> {
                static POLICIES: &[::graphql_orm::graphql::orm::RlsOperationPolicy] = &[
                    #(#policies),*
                ];
                static METADATA: ::std::sync::OnceLock<::graphql_orm::graphql::orm::RlsEntityMetadata> =
                    ::std::sync::OnceLock::new();
                ::core::option::Option::Some(METADATA.get_or_init(|| {
                    ::graphql_orm::graphql::orm::RlsEntityMetadata {
                        entity_name: #entity_name,
                        table_name: #table_name,
                        force: #force,
                        policies: POLICIES,
                    }
                }))
            }
        }
    }
}
