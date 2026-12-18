//! Implementation of `compose_schema_roots!`: declarative multi-backend
//! root-set composition with typed per-set `Database<B>` handles, per-set
//! exposure/ownership policy enforcement, and unified catalogues.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Ident, Token};

use super::plan::{
    GeneratedRootExposure, async_graphql_merged_object_derive, client_entity_source_tokens,
    described_result_type_tokens, emit_chunked_merged, handwritten_root_field_source_tokens,
    interpretation_entity_tokens, is_generated_exposed, operation_metadata_group_tokens,
    parse_ident_list, parse_max_page_limit, reject_duplicate, resolver_entity_source_tokens,
    root_field_source_tokens, schema_loader_tokens, schema_policy_value_tokens, select_schema_root,
    semantic_custom_operation_tokens, semantic_entity_source_tokens, semantic_type_source_tokens,
};
use crate::backend::{BackendKind, backend_dialect_expr, backend_marker_tokens, resolve_backend};
use crate::entity::{
    resolver_auth_mode_value_tokens, validate_resolver_auth_mode, validate_schema_policy,
};

const RESERVED_SET_LABELS: &[&str] = &[
    "schema",
    "query_root",
    "mutation_root",
    "subscription_root",
    "app_schema",
    "root_set_databases",
    "schema_builder",
    "schema_builder_with_limits",
    "try_schema_builder",
    "try_schema_builder_with_limits",
    "graphql_orm_operation_catalog",
    "graphql_orm_semantic_catalog",
    "graphql_orm_resolver_catalog",
    "graphql_orm_resolver_catalog_with_registrations",
    "graphql_orm_client_metadata",
    "graphql_orm_interpretation_fingerprint",
    "graphql_orm_root_sets",
    "graphql_orm_max_page_limit",
    "graphql_orm_schema_policy",
    "graphql_orm_entity_metadata",
    "graphql_orm_backup_entities",
    "graphql_orm_schema_snapshot",
    "graphql_orm_schema_target",
];

fn is_valid_snake_case_label(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_')
        && !name.ends_with('_')
        && !name.contains("__")
}

fn is_reserved_set_label(name: &str) -> bool {
    RESERVED_SET_LABELS.contains(&name)
        || name.starts_with("__gom")
        || name.starts_with("__graphql_orm")
}

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    expand_tokens(input.into()).into()
}

pub(crate) fn expand_tokens(input: proc_macro2::TokenStream) -> proc_macro2::TokenStream {
    let args = match syn::parse2::<ComposeSchemaRootsArgs>(input) {
        Ok(args) => args,
        Err(err) => return err.to_compile_error(),
    };
    match expand_planned(args) {
        Ok(tokens) => tokens,
        Err(err) => err.to_compile_error(),
    }
}

struct PlannedRootSet {
    spec: RootSetSpec,
    backend: BackendKind,
    backend_marker: proc_macro2::TokenStream,
    backend_dialect: proc_macro2::TokenStream,
    is_read_only: bool,
    /// Another root set of the composition uses the same backend.
    shares_backend: bool,
    emits_owned_schema_helpers: bool,
    mutation_allowlist: BTreeSet<String>,
    mutation_denylist: BTreeSet<String>,
    subscription_allowlist: BTreeSet<String>,
    subscription_denylist: BTreeSet<String>,
}

impl PlannedRootSet {
    fn generated_mutation_is_exposed(&self, entity: &Ident) -> bool {
        if self.is_read_only {
            return false;
        }
        is_generated_exposed(
            self.spec.generated_mutations,
            entity,
            &self.mutation_allowlist,
            &self.mutation_denylist,
        )
    }

    fn generated_subscription_is_exposed(&self, entity: &Ident) -> bool {
        if self.is_read_only {
            return self.spec.generated_subscriptions == GeneratedRootExposure::All;
        }
        is_generated_exposed(
            self.spec.generated_subscriptions,
            entity,
            &self.subscription_allowlist,
            &self.subscription_denylist,
        )
    }
}

fn plan_root_sets(
    args: ComposeSchemaRootsArgs,
) -> syn::Result<(ComposeSchemaRootsTop, Vec<PlannedRootSet>)> {
    let mut planned = Vec::with_capacity(args.root_sets.len());
    let mut seen_backends: Vec<(BackendKind, String)> = Vec::new();
    let mut seen_entities: BTreeMap<String, String> = BTreeMap::new();
    let mut seen_custom_roots: BTreeMap<String, String> = BTreeMap::new();

    for spec in args.root_sets {
        let label_str = spec.label.to_string();
        let backend = resolve_backend(
            Some(&spec.backend),
            spec.backend.span(),
            "compose_schema_roots!",
        )?;
        seen_backends.push((backend, label_str.clone()));

        let schema_policy_read_only = spec.schema_policy == "external_read_only";
        let backend_writable =
            backend != BackendKind::Mssql || spec.schema_policy == "external_writable";
        let is_read_only = !backend_writable || schema_policy_read_only;

        if is_read_only {
            if spec.generated_mutations != GeneratedRootExposure::None {
                return Err(syn::Error::new(
                    spec.generated_mutations_span,
                    format!(
                        "compose_schema_roots!: root set `{label_str}` is read-only ({} with \
                         schema_policy \"{}\") and must set `generated_mutations: \"none\"`",
                        backend.name(),
                        spec.schema_policy
                    ),
                ));
            }
            if !matches!(
                spec.generated_subscriptions,
                GeneratedRootExposure::None | GeneratedRootExposure::All
            ) {
                return Err(syn::Error::new(
                    spec.generated_subscriptions_span,
                    format!(
                        "compose_schema_roots!: root set `{label_str}` is read-only ({} with \
                         schema_policy \"{}\") and must set `generated_subscriptions: \"none\"`, \
                         or `generated_subscriptions: \"all\"` when every entity declares \
                         `changed_source = \"companion\"` (observed external Changed for read-only \
                         sets is tracked in #208)",
                        backend.name(),
                        spec.schema_policy
                    ),
                ));
            }
            if let Some(root) = spec
                .extra_mutation_types
                .first()
                .or_else(|| spec.described_mutation_types.first())
            {
                return Err(syn::Error::new(
                    root.span(),
                    format!(
                        "compose_schema_roots!: root set `{label_str}` is read-only; mutation \
                         custom root types are not supported"
                    ),
                ));
            }
            if let Some(root) = spec
                .extra_subscription_types
                .first()
                .or_else(|| spec.described_subscription_types.first())
            {
                return Err(syn::Error::new(
                    root.span(),
                    format!(
                        "compose_schema_roots!: root set `{label_str}` is read-only; subscription \
                         custom root types are not supported"
                    ),
                ));
            }
        }

        for entity in &spec.entities {
            let name = entity.to_string();
            if let Some(first_set) = seen_entities.insert(name.clone(), label_str.clone()) {
                return Err(syn::Error::new(
                    entity.span(),
                    if first_set == label_str {
                        format!(
                            "compose_schema_roots!: entity `{name}` is listed more than once in \
                             root set `{label_str}`"
                        )
                    } else {
                        format!(
                            "compose_schema_roots!: entity `{name}` is listed in both root set \
                             `{first_set}` and root set `{label_str}`; each entity may belong to \
                             only one root set"
                        )
                    },
                ));
            }
        }

        let custom_root_idents = spec
            .query_custom_ops
            .iter()
            .map(|entity| (format!("{entity}CustomOperations"), entity.span()))
            .chain(
                spec.extra_query_types
                    .iter()
                    .chain(&spec.described_query_types)
                    .chain(&spec.extra_mutation_types)
                    .chain(&spec.described_mutation_types)
                    .chain(&spec.extra_subscription_types)
                    .chain(&spec.described_subscription_types)
                    .map(|ident| (ident.to_string(), ident.span())),
            );
        for (custom_name, span) in custom_root_idents {
            if let Some(first_set) =
                seen_custom_roots.insert(custom_name.clone(), label_str.clone())
            {
                return Err(syn::Error::new(
                    span,
                    if first_set == label_str {
                        format!(
                            "compose_schema_roots!: custom root `{custom_name}` is listed more \
                             than once in root set `{label_str}`"
                        )
                    } else {
                        format!(
                            "compose_schema_roots!: custom root `{custom_name}` is listed in both \
                             root set `{first_set}` and root set `{label_str}`; each custom root \
                             may be composed only once"
                        )
                    },
                ));
            }
        }

        let mutation_allowlist = spec
            .generated_mutation_allowlist
            .iter()
            .map(ToString::to_string)
            .collect();
        let mutation_denylist = spec
            .generated_mutation_denylist
            .iter()
            .map(ToString::to_string)
            .collect();
        let subscription_allowlist = spec
            .generated_subscription_allowlist
            .iter()
            .map(ToString::to_string)
            .collect();
        let subscription_denylist = spec
            .generated_subscription_denylist
            .iter()
            .map(ToString::to_string)
            .collect();

        // Only owned non-MSSQL root sets (`managed`, `plan_only`,
        // `validate_only`) expose migration target and backup helpers.
        // Externally owned sets (`external_read_only`, `external_writable`) and
        // all MSSQL sets omit them at compile time.
        let emits_owned_schema_helpers = !is_read_only
            && backend != BackendKind::Mssql
            && matches!(
                spec.schema_policy.as_str(),
                "managed" | "plan_only" | "validate_only"
            );

        planned.push(PlannedRootSet {
            spec,
            backend,
            backend_marker: backend_marker_tokens(backend),
            backend_dialect: backend_dialect_expr(backend),
            is_read_only,
            shares_backend: false,
            emits_owned_schema_helpers,
            mutation_allowlist,
            mutation_denylist,
            subscription_allowlist,
            subscription_denylist,
        });
    }

    check_shared_backend_sources(&mut planned, &seen_backends)?;

    let top = ComposeSchemaRootsTop {
        auth: args.auth,
        require_policies: args.require_policies,
        max_page_limit: args.max_page_limit,
        client_metadata: args.client_metadata,
        federation: args.federation,
        semantic_types: args.semantic_types,
    };
    Ok((top, planned))
}

/// Root sets may share a backend only when each declares a distinct
/// `source_label`: generated resolvers then reach each set's own handle,
/// never one looked up by backend type, and startup admits each set only
/// the handle labelled for it.
fn check_shared_backend_sources(
    planned: &mut [PlannedRootSet],
    backends: &[(BackendKind, String)],
) -> syn::Result<()> {
    let mut seen_labels: BTreeMap<String, String> = BTreeMap::new();
    for set in planned.iter() {
        if let Some(lit) = &set.spec.source_label {
            let label_str = set.spec.label.to_string();
            if let Some(first_set) = seen_labels.insert(lit.value(), label_str.clone()) {
                return Err(syn::Error::new(
                    lit.span(),
                    format!(
                        "compose_schema_roots!: root sets `{first_set}` and `{label_str}` both \
                         declare source_label {:?}; source labels must be distinct",
                        lit.value()
                    ),
                ));
            }
        }
    }
    for set in planned.iter_mut() {
        let sharing: Vec<&str> = backends
            .iter()
            .filter(|(backend, _)| *backend == set.backend)
            .map(|(_, label)| label.as_str())
            .collect();
        set.shares_backend = sharing.len() > 1;
        if set.shares_backend && set.spec.source_label.is_none() {
            let label_str = set.spec.label.to_string();
            return Err(syn::Error::new(
                set.spec.backend.span(),
                format!(
                    "compose_schema_roots!: root sets `{}` share backend \"{}\"; root set \
                     `{label_str}` declares no `source_label`. Every root set on a shared \
                     backend must declare a distinct `source_label: \"...\"`, and its \
                     Database must carry the same label (`Database::with_source_label`).",
                    sharing.join("`, `"),
                    set.backend.name()
                ),
            ));
        }
    }
    Ok(())
}

struct ComposeSchemaRootsTop {
    auth: Option<String>,
    require_policies: bool,
    max_page_limit: Option<u32>,
    client_metadata: bool,
    federation: bool,
    semantic_types: Vec<Ident>,
}

fn expand_planned(args: ComposeSchemaRootsArgs) -> syn::Result<proc_macro2::TokenStream> {
    let (top, sets) = plan_root_sets(args)?;
    let span = Span::mixed_site();

    let schema_auth_data = match top.auth.as_deref() {
        Some(auth) => {
            let schema_auth_mode = resolver_auth_mode_value_tokens(auth, span)?;
            quote! {
                let builder = builder.data(::graphql_orm::graphql::auth::ResolverAuthConfig::new(
                    #schema_auth_mode
                ));
            }
        }
        None => quote! {},
    };
    let federation_enable = if top.federation {
        quote! { let builder = builder.enable_federation(); }
    } else {
        quote! {}
    };

    let declared_page_maximum = top.max_page_limit.unwrap_or(100);
    let page_maximum_const = quote! {
        /// The maximum page limit of this composed schema: the one declared
        /// with `compose_schema_roots!(max_page_limit: ...)`, or 100. The
        /// semantic catalogue publishes it, and the schema builder refuses any
        /// `Database` configured with a different maximum.
        pub const GRAPHQL_ORM_MAX_PAGE_LIMIT: ::std::option::Option<u32> =
            ::std::option::Option::Some(#declared_page_maximum);
    };

    // Union collections across all root sets.
    let mut all_entities: Vec<&Ident> = Vec::new();
    let mut query_custom_op_streams: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut query_types: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut mutation_custom_op_streams: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut mutation_types: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut subscription_custom_op_streams: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut subscription_types: Vec<proc_macro2::TokenStream> = Vec::new();

    let mut operation_metadata_groups: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut semantic_entity_items: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut semantic_custom_operation_items: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut described_result_type_items: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut resolver_sources: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut client_metadata_sources: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut interpretation_set_entries: Vec<proc_macro2::TokenStream> = Vec::new();

    let mut generated_queries: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut generated_mutations: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut generated_subscriptions: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut mutation_opt_outs: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut subscription_opt_outs: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut exposed_subscription_entities: Vec<&Ident> = Vec::new();

    let mut const_assertions: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut per_set_modules: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut set_labels: Vec<&Ident> = Vec::new();
    let mut set_label_strs: Vec<String> = Vec::new();
    let mut schema_loader_data: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut set_shares_backend: Vec<bool> = Vec::new();
    let mut source_data: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut multi_source_backends: Vec<BackendKind> = Vec::new();

    for (set_index, set) in sets.iter().enumerate() {
        let label = &set.spec.label;
        let label_str = label.to_string();
        let backend_name = set.backend.name();
        let backend_marker = &set.backend_marker;
        let backend_dialect = &set.backend_dialect;
        let schema_policy_value =
            schema_policy_value_tokens(&set.spec.schema_policy, label.span())?;
        let db_expr = quote! { databases.#label };

        set_labels.push(label);
        set_label_strs.push(label_str.clone());
        set_shares_backend.push(set.shares_backend);

        // Each set's handle is shared by its root-set binding and, on a
        // backend another set also uses, by every entity of the set. A
        // shared backend gets no handle looked up by backend type.
        let source_ident = quote::format_ident!("__gom_source_{}", label, span = span);
        let entity_bindings: Vec<proc_macro2::TokenStream> = if set.shares_backend {
            set.spec
                .entities
                .iter()
                .map(|entity| {
                    quote! {
                        let builder = builder.data(
                            ::graphql_orm::db::EntityDatabase::<#entity, #backend_marker>::__generated(
                                ::std::sync::Arc::clone(&#source_ident),
                            ),
                        );
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let bare_handle = if set.shares_backend {
            if !multi_source_backends.contains(&set.backend) {
                multi_source_backends.push(set.backend);
                quote! {
                    let builder = builder.data(
                        ::graphql_orm::db::MultiSourceBackend::<#backend_marker>::__generated(),
                    );
                }
            } else {
                quote! {}
            }
        } else {
            quote! { let builder = builder.data(databases.#label.clone()); }
        };
        source_data.push(quote! {
            let #source_ident = ::std::sync::Arc::new(databases.#label.clone());
            #bare_handle
            let builder = builder.data(
                ::graphql_orm::graphql::orm::RootSetDatabase::<#label::RootSet>::__generated(
                    ::std::sync::Arc::clone(&#source_ident),
                ),
            );
            #(#entity_bindings)*
        });

        // Other sets' entity names for compile-time cross-set relation checks.
        let other_sets_tokens: Vec<proc_macro2::TokenStream> = sets
            .iter()
            .enumerate()
            .filter(|(other_index, _)| *other_index != set_index)
            .map(|(_, other)| {
                let other_label = other.spec.label.to_string();
                let other_entities = &other.spec.entities;
                quote! { (#other_label, &[#(stringify!(#other_entities)),*]) }
            })
            .collect();

        // Per-set custom roots.
        for entity in &set.spec.query_custom_ops {
            let name = quote::format_ident!("{}CustomOperations", entity, span = span);
            query_custom_op_streams.push(quote! { #name });
        }
        for root in &set.spec.extra_query_types {
            query_custom_op_streams.push(quote! { #root });
        }
        for root in &set.spec.described_query_types {
            query_custom_op_streams.push(quote! { #root });
        }
        for root in set
            .spec
            .extra_mutation_types
            .iter()
            .chain(&set.spec.described_mutation_types)
        {
            mutation_custom_op_streams.push(quote! { #root });
        }
        for root in set
            .spec
            .extra_subscription_types
            .iter()
            .chain(&set.spec.described_subscription_types)
        {
            subscription_custom_op_streams.push(quote! { #root });
        }
        for root in set
            .spec
            .semantic_custom_operations
            .iter()
            .chain(&set.spec.described_query_types)
            .chain(&set.spec.described_mutation_types)
            .chain(&set.spec.described_subscription_types)
        {
            semantic_custom_operation_items.push(semantic_custom_operation_tokens(root));
        }
        for root in set
            .spec
            .described_query_types
            .iter()
            .chain(&set.spec.described_mutation_types)
            .chain(&set.spec.described_subscription_types)
        {
            described_result_type_items.push(described_result_type_tokens(root));
        }

        // Per-set subscription allowlist opt-out check.
        for entity in &set.spec.generated_subscription_allowlist {
            let message = format!(
                "compose_schema_roots!: `{entity}` in root set `{label_str}` is listed in \
                 `generated_subscription_allowlist` but declares `subscriptions = false`"
            );
            const_assertions.push(quote! {
                const _: () = ::std::assert!(
                    !#entity::__GOM_SUBSCRIPTIONS_OPTED_OUT,
                    #message
                );
            });
        }

        let mut set_entity_exposures: Vec<proc_macro2::TokenStream> = Vec::new();
        let mut set_interpretation_entities: Vec<proc_macro2::TokenStream> = Vec::new();

        for entity in &set.spec.entities {
            let mutations_exposed = set.generated_mutation_is_exposed(entity);
            let subscriptions_exposed = set.generated_subscription_is_exposed(entity);

            all_entities.push(entity);

            // Compile-time entity backend, schema_policy, cross-set relation, and require_policies checks.
            const_assertions.push(quote! {
                const _: () = {
                    ::graphql_orm::graphql::orm::assert_root_set_entity_backend(
                        #label_str,
                        #backend_name,
                        stringify!(#entity),
                        #entity::__GOM_BACKEND,
                    );
                    ::graphql_orm::graphql::orm::assert_root_set_entity_schema_policy(
                        #label_str,
                        #backend_name,
                        #schema_policy_value,
                        stringify!(#entity),
                        <#entity as ::graphql_orm::graphql::orm::DatabaseEntity>::SCHEMA_POLICY,
                    );
                    ::graphql_orm::graphql::orm::assert_no_cross_set_relation_targets(
                        #label_str,
                        stringify!(#entity),
                        #entity::__GOM_RELATION_TARGETS,
                        &[#(#other_sets_tokens),*],
                    );
                };
            });

            if set.is_read_only && subscriptions_exposed {
                let schema_policy_str = &set.spec.schema_policy;
                const_assertions.push(quote! {
                    const _: () = {
                        ::graphql_orm::graphql::orm::assert_root_set_readonly_changed_source(
                            #label_str,
                            #backend_name,
                            #schema_policy_str,
                            stringify!(#entity),
                            #entity::__GOM_TRUSTED_CHANGED_SOURCE,
                        );
                    };
                });
            }

            if top.require_policies {
                let message = format!(
                    "compose_schema_roots! `require_policies: true`: entity `{entity}` in root \
                     set `{label_str}` declares no policy decision; add `read_policy` or \
                     `write_policy` to its entity attribute, or mark it deliberately open with \
                     `policy = \"open\"` (or public with `auth = \"none\"`)"
                );
                const_assertions.push(quote! {
                    const _: () = ::std::assert!(
                        <#entity as ::graphql_orm::graphql::orm::Entity>::POLICY_DECISION_DECLARED,
                        #message
                    );
                });
            }

            let queries_ident = quote::format_ident!("{}Queries", entity, span = span);
            query_types.push(quote! { #queries_ident });
            generated_queries.push(root_field_source_tokens(entity, "__GOM_QUERY_ROOT_FIELDS"));

            if mutations_exposed {
                let mutations_ident = quote::format_ident!("{}Mutations", entity, span = span);
                mutation_types.push(quote! { #mutations_ident });
                generated_mutations.push(root_field_source_tokens(
                    entity,
                    "__GOM_MUTATION_ROOT_FIELDS",
                ));
                mutation_opt_outs.push(quote! { #entity::__GOM_MUTATIONS_OPTED_OUT });
            }
            if subscriptions_exposed {
                let subscriptions_ident =
                    quote::format_ident!("{}Subscriptions", entity, span = span);
                subscription_types.push(quote! { #subscriptions_ident });
                generated_subscriptions.push(root_field_source_tokens(
                    entity,
                    "__GOM_SUBSCRIPTION_ROOT_FIELDS",
                ));
                subscription_opt_outs.push(quote! { #entity::__GOM_SUBSCRIPTIONS_OPTED_OUT });
                exposed_subscription_entities.push(entity);
            }

            operation_metadata_groups.push(operation_metadata_group_tokens(
                entity,
                mutations_exposed,
                subscriptions_exposed,
            ));
            semantic_entity_items.push(semantic_entity_source_tokens(entity));
            resolver_sources.push(resolver_entity_source_tokens(entity));
            if top.client_metadata {
                client_metadata_sources.push(client_entity_source_tokens(entity, backend_marker));
            }
            set_interpretation_entities.push(interpretation_entity_tokens(entity, backend_marker));
            schema_loader_data.push(schema_loader_tokens(entity, backend_marker, &db_expr));

            set_entity_exposures.push(quote! {
                ::graphql_orm::graphql::orm::GraphqlRootSetEntityExposure::__generated(
                    stringify!(#entity),
                    #mutations_exposed,
                    #subscriptions_exposed,
                )
            });
        }

        interpretation_set_entries.push(quote! {
            (#backend_name, &[#(#set_interpretation_entities),*][..])
        });

        let set_entities = &set.spec.entities;
        let owned_helpers = if set.emits_owned_schema_helpers {
            quote! {
                /// Returns backup descriptors for every entity in this root set.
                pub fn graphql_orm_backup_entities(
                ) -> ::std::vec::Vec<::graphql_orm::graphql::orm::EntityBackupDescriptor> {
                    ::graphql_orm::graphql::orm::backup_descriptors_from_entities(
                        &graphql_orm_entity_metadata(),
                    )
                }

                /// Builds the migration target for every entity in this root set.
                pub fn graphql_orm_schema_target(
                ) -> ::graphql_orm::graphql::orm::SchemaTarget {
                    ::graphql_orm::graphql::orm::SchemaTarget::from_entities(
                        &graphql_orm_entity_metadata(),
                        &[
                            #(<super::#set_entities as ::graphql_orm::graphql::orm::DatabaseRls>::rls_metadata()),*
                        ],
                    )
                }
            }
        } else {
            quote! {}
        };

        let mod_doc = format!(
            "Generated root-set metadata and descriptors for the `{label_str}` ({backend_name}) root set."
        );
        let (descriptor_source_label, source_label_const) = match &set.spec.source_label {
            Some(source_label) => (
                quote! { .__with_source_label(#source_label) },
                quote! {
                    const SOURCE_LABEL: ::core::option::Option<&'static str> =
                        ::core::option::Option::Some(#source_label);
                },
            ),
            None => (quote! {}, quote! {}),
        };
        per_set_modules.push(quote! {
            #[doc = #mod_doc]
            pub mod #label {
                /// Resolved backend marker type for this root set.
                pub type Backend = #backend_marker;

                /// Marker type implementing [`GraphqlRootSet`](::graphql_orm::graphql::orm::GraphqlRootSet)
                /// for this root set.
                pub struct RootSet;

                impl ::graphql_orm::graphql::orm::GraphqlRootSet for RootSet {
                    type Backend = Backend;
                    const LABEL: &'static str = #label_str;
                    const SCHEMA_POLICY: ::graphql_orm::graphql::orm::SchemaPolicy = #schema_policy_value;
                    const DESCRIPTOR: &'static ::graphql_orm::graphql::orm::GraphqlRootSetDescriptor =
                        &::graphql_orm::graphql::orm::GraphqlRootSetDescriptor::__generated(
                            #label_str,
                            #backend_name,
                            #schema_policy_value,
                            &[#(#set_entity_exposures),*],
                        )#descriptor_source_label;
                    #source_label_const
                }

                /// Returns entity metadata for every entity in this root set.
                pub fn graphql_orm_entity_metadata(
                ) -> ::std::vec::Vec<&'static ::graphql_orm::graphql::orm::EntityMetadata> {
                    ::std::vec![
                        #(<super::#set_entities as ::graphql_orm::graphql::orm::Entity>::metadata()),*
                    ]
                }

                /// Builds a schema validation/drift snapshot for this root set.
                pub fn graphql_orm_schema_snapshot(
                    migration_version: impl ::std::convert::Into<::std::string::String>,
                ) -> ::graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot {
                    ::graphql_orm::graphql::orm::schema_snapshot_from_entities(
                        #backend_dialect,
                        migration_version,
                        &graphql_orm_entity_metadata(),
                    )
                }

                #owned_helpers
            }
        });
    }

    let semantic_type_items: Vec<proc_macro2::TokenStream> = top
        .semantic_types
        .iter()
        .map(semantic_type_source_tokens)
        .collect();

    // Non-empty query root check across the union.
    let non_empty_query_root_check = if query_custom_op_streams.is_empty()
        && !all_entities.is_empty()
    {
        quote! {
            const _: () = ::std::assert!(
                ::graphql_orm::graphql::orm::has_generated_root_fields(&[#(#generated_queries),*]),
                "compose_schema_roots!: every entity omits generated queries (`queries = false`) and no custom query root is composed; GraphQL schemas require at least one Query field"
            );
        }
    } else {
        quote! {}
    };

    // Compile-time root field collision checks across the union of all sets.
    let handwritten_queries: Vec<proc_macro2::TokenStream> = query_custom_op_streams
        .iter()
        .map(handwritten_root_field_source_tokens)
        .collect();
    let handwritten_mutations: Vec<proc_macro2::TokenStream> = mutation_custom_op_streams
        .iter()
        .map(handwritten_root_field_source_tokens)
        .collect();
    let handwritten_subscriptions: Vec<proc_macro2::TokenStream> = subscription_custom_op_streams
        .iter()
        .map(handwritten_root_field_source_tokens)
        .collect();

    let root_field_collision_check = quote! {
        #[allow(long_running_const_eval)]
        const _: () = {
            ::graphql_orm::graphql::orm::assert_unique_root_fields(
                "Query",
                &[#(#generated_queries),*],
                &[#(#handwritten_queries),*],
            );
            ::graphql_orm::graphql::orm::assert_unique_root_fields(
                "Mutation",
                &[#(#generated_mutations),*],
                &[#(#handwritten_mutations),*],
            );
            ::graphql_orm::graphql::orm::assert_unique_root_fields(
                "Subscription",
                &[#(#generated_subscriptions),*],
                &[#(#handwritten_subscriptions),*],
            );
        };
    };

    // Non-panicking build-time handwritten root field declaration checks.
    let root_field_declaration_check = quote! {
        #(
            ::graphql_orm::graphql::orm::check_declared_object_root_fields::<#query_custom_op_streams>(
                stringify!(#query_custom_op_streams),
                <#query_custom_op_streams as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>::ROOT_FIELD_NAMES,
            )?;
        )*
        #(
            ::graphql_orm::graphql::orm::check_declared_object_root_fields::<#mutation_custom_op_streams>(
                stringify!(#mutation_custom_op_streams),
                <#mutation_custom_op_streams as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>::ROOT_FIELD_NAMES,
            )?;
        )*
        #(
            ::graphql_orm::graphql::orm::check_declared_subscription_root_fields::<#subscription_custom_op_streams>(
                stringify!(#subscription_custom_op_streams),
                <#subscription_custom_op_streams as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>::ROOT_FIELD_NAMES,
            )?;
        )*
    };

    // Merged root objects / subscriptions across the union of exposed entity roots.
    let query_custom_chunk =
        (!query_custom_op_streams.is_empty()).then_some(query_custom_op_streams.as_slice());
    let query_root = emit_chunked_merged(
        "Query",
        query_custom_chunk,
        &query_types,
        async_graphql_merged_object_derive(),
    );

    let mutation_custom_chunk =
        (!mutation_custom_op_streams.is_empty()).then_some(mutation_custom_op_streams.as_slice());
    let mutation_root = if mutation_custom_chunk.is_none() && mutation_types.is_empty() {
        quote! {
            /// Empty GraphQL mutation root (no composed root set exposes mutations).
            pub type MutationRoot = ::graphql_orm::async_graphql::EmptyMutation;
        }
    } else {
        emit_chunked_merged(
            "Mutation",
            mutation_custom_chunk,
            &mutation_types,
            async_graphql_merged_object_derive(),
        )
    };
    let (mutation_selection, mutation_schema_type) = select_schema_root(
        "Mutation",
        quote! { ::graphql_orm::async_graphql::EmptyMutation },
        &generated_mutations,
        &mutation_opt_outs,
        mutation_custom_chunk.is_some(),
    );

    let subscription_custom_chunk = (!subscription_custom_op_streams.is_empty())
        .then_some(subscription_custom_op_streams.as_slice());
    let subscription_root = if subscription_custom_chunk.is_none() && subscription_types.is_empty()
    {
        quote! {
            /// Empty GraphQL subscription root (no composed root set exposes subscriptions).
            pub type SubscriptionRoot = ::graphql_orm::async_graphql::EmptySubscription;
        }
    } else {
        emit_chunked_merged(
            "Subscription",
            subscription_custom_chunk,
            &subscription_types,
            quote! { ::graphql_orm::async_graphql::MergedSubscription },
        )
    };
    let (subscription_selection, subscription_schema_type) = select_schema_root(
        "Subscription",
        quote! { ::graphql_orm::async_graphql::EmptySubscription },
        &generated_subscriptions,
        &subscription_opt_outs,
        subscription_custom_chunk.is_some(),
    );

    // Client metadata helper (when opted in).
    let client_metadata_helper = if top.client_metadata {
        quote! {
            /// Returns the client-facing companion metadata of
            /// [`graphql_orm_semantic_catalog`]: the fields each generated
            /// `Changed` stream can carry, each declared lifetime field and
            /// each public relationship's key mapping across all composed root
            /// sets.
            ///
            /// The metadata is descriptive. It grants no resolver, field, row,
            /// database or provider authority, and the server never enforces it.
            pub fn graphql_orm_client_metadata(
            ) -> &'static ::graphql_orm::graphql::orm::GraphqlClientMetadata {
                static METADATA: ::std::sync::OnceLock<
                    ::graphql_orm::graphql::orm::GraphqlClientMetadata
                > = ::std::sync::OnceLock::new();
                METADATA.get_or_init(|| {
                    ::graphql_orm::graphql::orm::compose_client_metadata(
                        graphql_orm_semantic_catalog(),
                        &[#(#client_metadata_sources),*],
                    )
                })
            }
        }
    } else {
        quote! {}
    };

    // Per-set metadata bindings used in try_schema_builder_with_limits.
    let set_meta_idents: Vec<Ident> = set_labels
        .iter()
        .map(|label| quote::format_ident!("__gom_meta_{}", label, span = span))
        .collect();

    Ok(quote! {
        #(#const_assertions)*
        #non_empty_query_root_check
        #query_root
        #mutation_root
        #subscription_root
        #mutation_selection
        #subscription_selection
        #root_field_collision_check

        #(#per_set_modules)*

        /// Composed `async-graphql` schema type for all declared root sets.
        pub type AppSchema = ::graphql_orm::async_graphql::Schema<
            QueryRoot,
            #mutation_schema_type,
            #subscription_schema_type,
        >;
        type __GomSchemaBuilder = ::graphql_orm::async_graphql::SchemaBuilder<
            QueryRoot,
            #mutation_schema_type,
            #subscription_schema_type,
        >;

        #page_maximum_const

        /// Descriptive metadata for every root set in this composed schema.
        ///
        /// Descriptors are informative only and do not enter any operation,
        /// semantic, resolver, client, or interpretation fingerprint.
        pub const GRAPHQL_ORM_ROOT_SETS: &[::graphql_orm::graphql::orm::GraphqlRootSetDescriptor] = &[
            #(*<#set_labels::RootSet as ::graphql_orm::graphql::orm::GraphqlRootSet>::DESCRIPTOR),*
        ];

        /// Typed database handles for every root set in this composed schema.
        ///
        /// Each root set has one required field parameterized by its resolved
        /// backend marker type. Omitting a handle or passing a database for the
        /// wrong backend is a compile error.
        #[derive(::std::clone::Clone, ::std::fmt::Debug)]
        pub struct RootSetDatabases {
            #(
                /// Database handle serving the corresponding root set.
                pub #set_labels: ::graphql_orm::db::Database<#set_labels::Backend>,
            )*
        }

        #client_metadata_helper

        /// Returns the resolver catalogue of [`graphql_orm_semantic_catalog`]:
        /// every generated relationship field this composed schema serves and
        /// every entity it resolves by a generated Federation key.
        ///
        /// # Errors
        ///
        /// Returns an error when either underlying catalogue fails to compose
        /// or when the resolver catalogue fails validation.
        pub fn graphql_orm_resolver_catalog() -> ::std::result::Result<
            &'static ::graphql_orm::graphql::orm::GraphqlResolverCatalog,
            &'static ::graphql_orm::graphql::orm::GraphqlSemanticError,
        > {
            static CATALOG: ::std::sync::OnceLock<
                ::std::result::Result<
                    ::graphql_orm::graphql::orm::GraphqlResolverCatalog,
                    ::graphql_orm::graphql::orm::GraphqlSemanticError,
                >
            > = ::std::sync::OnceLock::new();
            CATALOG.get_or_init(|| graphql_orm_resolver_catalog_with_registrations([]))
                .as_ref()
        }

        /// Composes an owned v1 resolver catalogue with explicit handwritten
        /// relationship registrations in addition to mounted generated resolvers.
        ///
        /// # Errors
        ///
        /// Returns an error if any catalogue fails to compose or a registration
        /// conflicts with the generated resolvers or fails validation.
        pub fn graphql_orm_resolver_catalog_with_registrations(
            registrations: impl ::std::iter::IntoIterator<
                Item = ::graphql_orm::graphql::orm::GraphqlHandwrittenResolverRegistration,
            >,
        ) -> ::std::result::Result<
            ::graphql_orm::graphql::orm::GraphqlResolverCatalog,
            ::graphql_orm::graphql::orm::GraphqlSemanticError,
        > {
            ::graphql_orm::graphql::orm::compose_resolver_catalog_with_registrations::<QueryRoot>(
                __graphql_orm_try_semantic_catalog().map_err(::std::clone::Clone::clone)?,
                ::std::vec![#(#resolver_sources),*],
                __graphql_orm_custom_semantic_sources(),
                registrations,
            )
        }

        /// Returns this composed schema's interpretation fingerprint.
        ///
        /// Each entity carries its backend dialect and entries are sorted
        /// canonically; root-set labels and declaration order do not enter the
        /// fingerprint. See
        /// [`graphql_orm::graphql::orm::interpretation_fingerprint_for_root_sets`].
        pub fn graphql_orm_interpretation_fingerprint(
            salt: ::std::option::Option<&str>,
        ) -> ::std::string::String {
            ::graphql_orm::graphql::orm::interpretation_fingerprint_for_root_sets(
                &[#(#interpretation_set_entries),*],
                salt,
            )
        }

        /// Returns deterministic generated resolver metadata across all
        /// composed root sets.
        ///
        /// # Panics
        ///
        /// Panics on a repeated entity identity during catalogue composition.
        pub fn graphql_orm_operation_catalog(
        ) -> &'static ::graphql_orm::graphql::orm::GraphqlOperationCatalog {
            __graphql_orm_try_operation_catalog().unwrap_or_else(|error| panic!("{}", error))
        }

        fn __graphql_orm_try_operation_catalog() -> ::std::result::Result<
            &'static ::graphql_orm::graphql::orm::GraphqlOperationCatalog,
            &'static ::graphql_orm::graphql::orm::GraphqlOperationCatalogError,
        > {
            static CATALOG: ::std::sync::OnceLock<
                ::std::result::Result<
                    ::graphql_orm::graphql::orm::GraphqlOperationCatalog,
                    ::graphql_orm::graphql::orm::GraphqlOperationCatalogError,
                >
            > = ::std::sync::OnceLock::new();
            CATALOG.get_or_init(|| {
                let groups: &[(
                    &'static [
                        ::graphql_orm::graphql::orm::GeneratedGraphqlOperationDescriptor
                    ],
                    bool,
                    bool,
                )] = &[
                    #(#operation_metadata_groups),*
                ];
                ::graphql_orm::graphql::orm::GraphqlOperationCatalog::try_compose(
                    groups.iter().copied(),
                )
            })
            .as_ref()
        }

        /// Returns the canonical public GraphQL semantic catalogue across all
        /// composed root sets.
        pub fn graphql_orm_semantic_catalog(
        ) -> &'static ::graphql_orm::graphql::orm::GraphqlSemanticCatalog {
            __graphql_orm_try_semantic_catalog()
                .expect("macro-generated GraphQL semantic catalogue must validate")
        }

        fn __graphql_orm_custom_semantic_sources(
        ) -> &'static [::graphql_orm::graphql::orm::GraphqlSemanticEntitySource] {
            static SOURCES: ::std::sync::OnceLock<
                ::std::vec::Vec<::graphql_orm::graphql::orm::GraphqlSemanticEntitySource>,
            > = ::std::sync::OnceLock::new();
            SOURCES.get_or_init(|| {
                ::std::iter::IntoIterator::into_iter([#(#semantic_type_items),*])
                    #(.chain(#described_result_type_items))*
                    .collect()
            })
        }

        /// The composed semantic catalogue, or the error its composition returned.
        #[doc(hidden)]
        pub fn __graphql_orm_try_semantic_catalog() -> ::std::result::Result<
            &'static ::graphql_orm::graphql::orm::GraphqlSemanticCatalog,
            &'static ::graphql_orm::graphql::orm::GraphqlSemanticError,
        > {
            static CATALOG: ::std::sync::OnceLock<
                ::std::result::Result<
                    ::graphql_orm::graphql::orm::GraphqlSemanticCatalog,
                    ::graphql_orm::graphql::orm::GraphqlSemanticError,
                >
            > = ::std::sync::OnceLock::new();
            CATALOG.get_or_init(|| {
                let operation_catalog =
                    __graphql_orm_try_operation_catalog().map_err(|&error| error)?;
                ::graphql_orm::graphql::orm::GraphqlSemanticCatalog::compose_with_custom_sources(
                    [#(#semantic_entity_items),*],
                    __graphql_orm_custom_semantic_sources().iter().copied(),
                    operation_catalog,
                    ::std::iter::empty()
                        #(.chain(#semantic_custom_operation_items))*,
                    |entity| ::graphql_orm::graphql::orm::with_declared_page_maximum(
                        entity,
                        GRAPHQL_ORM_MAX_PAGE_LIMIT,
                    ),
                )
            })
            .as_ref()
        }

        /// Build the composed schema with default query limits, panicking on
        /// any build-time composition validation error.
        ///
        /// Prefer [`try_schema_builder`] to handle
        /// [`RootSetCompositionError`](::graphql_orm::graphql::orm::RootSetCompositionError)
        /// without panicking.
        pub fn schema_builder(databases: RootSetDatabases) -> __GomSchemaBuilder {
            schema_builder_with_limits(
                databases,
                ::graphql_orm::graphql::orm::SchemaLimits::default(),
            )
        }

        /// Build the composed schema with explicit query limits, panicking on
        /// any build-time composition validation error.
        ///
        /// Prefer [`try_schema_builder_with_limits`] to handle
        /// [`RootSetCompositionError`](::graphql_orm::graphql::orm::RootSetCompositionError)
        /// without panicking.
        pub fn schema_builder_with_limits(
            databases: RootSetDatabases,
            limits: ::graphql_orm::graphql::orm::SchemaLimits,
        ) -> __GomSchemaBuilder {
            match try_schema_builder_with_limits(databases, limits) {
                ::core::result::Result::Ok(builder) => builder,
                ::core::result::Result::Err(error) => panic!("{}", error),
            }
        }

        /// Validate all root sets and build the composed schema with default
        /// query limits.
        ///
        /// # Errors
        ///
        /// Returns a [`RootSetCompositionError`](::graphql_orm::graphql::orm::RootSetCompositionError)
        /// for catalogue conflicts, duplicate GraphQL type names, cross-set
        /// relations, undeclared handwritten root fields, database policy,
        /// source-label, access-mode or page-maximum mismatches,
        /// uncoded-callback policy disagreement, or Keyset read-policy
        /// contradictions.
        pub fn try_schema_builder(
            databases: RootSetDatabases,
        ) -> ::std::result::Result<
            __GomSchemaBuilder,
            ::graphql_orm::graphql::orm::RootSetCompositionError,
        > {
            try_schema_builder_with_limits(
                databases,
                ::graphql_orm::graphql::orm::SchemaLimits::default(),
            )
        }

        /// Validate all root sets and build the composed schema with explicit
        /// query limits.
        ///
        /// # Errors
        ///
        /// Returns a [`RootSetCompositionError`](::graphql_orm::graphql::orm::RootSetCompositionError)
        /// for any build-time composition or database-admission failure.
        pub fn try_schema_builder_with_limits(
            databases: RootSetDatabases,
            limits: ::graphql_orm::graphql::orm::SchemaLimits,
        ) -> ::std::result::Result<
            __GomSchemaBuilder,
            ::graphql_orm::graphql::orm::RootSetCompositionError,
        > {
            let operation_catalog = __graphql_orm_try_operation_catalog()
                .map_err(|&error| ::graphql_orm::graphql::orm::RootSetCompositionError::OperationCatalog(error))?;
            ::graphql_orm::graphql::orm::validate_unique_graphql_type_names(
                &[
                    #(::graphql_orm::graphql::orm::RootSetTypeIdentity::of::<#all_entities>()),*
                ],
                __graphql_orm_custom_semantic_sources(),
            )?;
            let _semantic_catalog = __graphql_orm_try_semantic_catalog()
                .map_err(|error| {
                    ::graphql_orm::graphql::orm::RootSetCompositionError::SemanticCatalog(
                        ::std::clone::Clone::clone(error),
                    )
                })?;
            #(
                let #set_meta_idents = #set_labels::graphql_orm_entity_metadata();
            )*
            ::graphql_orm::graphql::orm::validate_root_set_relations(&[
                #((#set_label_strs, #set_meta_idents.as_slice())),*
            ])?;
            #root_field_declaration_check
            #(
                ::graphql_orm::graphql::orm::admit_root_set_database::<#set_labels::RootSet>(
                    &databases.#set_labels,
                )?;
                ::graphql_orm::graphql::orm::admit_root_set_source::<#set_labels::RootSet>(
                    &databases.#set_labels,
                    #set_shares_backend,
                )?;
                ::graphql_orm::graphql::orm::admit_root_set_page_maximum(
                    #set_label_strs,
                    &databases.#set_labels,
                    GRAPHQL_ORM_MAX_PAGE_LIMIT,
                )?;
                ::graphql_orm::graphql::orm::admit_root_set_keyset_read_policies(
                    #set_label_strs,
                    &databases.#set_labels,
                    operation_catalog,
                    &#set_meta_idents,
                )?;
            )*
            let __gom_uncoded_callbacks =
                ::graphql_orm::graphql::orm::admit_root_set_uncoded_callback_policy(&[
                    #((
                        #set_label_strs,
                        databases.#set_labels.exposes_uncoded_callback_messages(),
                    )),*
                ])?;
            let __gom_scope_matching =
                ::graphql_orm::graphql::orm::admit_root_set_scope_matching(&[
                    #((
                        #set_label_strs,
                        databases.#set_labels.scope_matching(),
                    )),*
                ])?;
            let builder = ::graphql_orm::async_graphql::Schema::build(
                QueryRoot::default(),
                ::std::default::Default::default(),
                ::std::default::Default::default(),
            )
            .data(__gom_scope_matching)
            .data(::graphql_orm::graphql::orm::DeclaredPageMaximum(GRAPHQL_ORM_MAX_PAGE_LIMIT))
            .extension(::graphql_orm::graphql::orm::PageMaximumValidation)
            .extension(::graphql_orm::graphql::errors::UncodedCallbackMessages(
                __gom_uncoded_callbacks,
            ))
            .extension(::graphql_orm::graphql::input_validation::GeneratedInputValidation)
            .extension(::graphql_orm::graphql::subscriptions::GeneratedSubscriptionAdmission(
                ::std::iter::IntoIterator::into_iter(
                    &[#(#exposed_subscription_entities::__GOM_SUBSCRIPTION_ROOT_FIELDS),*] as &[&[&str]],
                )
                .flat_map(|fields| fields.iter().copied())
                .collect(),
            ));
            #(#source_data)*
            let builder = limits.apply(builder);
            #federation_enable
            #schema_auth_data
            #(#schema_loader_data)*
            ::core::result::Result::Ok(builder)
        }
    })
}

struct ComposeSchemaRootsArgs {
    auth: Option<String>,
    require_policies: bool,
    max_page_limit: Option<u32>,
    client_metadata: bool,
    federation: bool,
    semantic_types: Vec<Ident>,
    root_sets: Vec<RootSetSpec>,
}

struct RootSetSpec {
    label: Ident,
    backend: syn::LitStr,
    source_label: Option<syn::LitStr>,
    schema_policy: String,
    generated_mutations: GeneratedRootExposure,
    generated_mutations_span: Span,
    generated_subscriptions: GeneratedRootExposure,
    generated_subscriptions_span: Span,
    entities: Vec<Ident>,
    query_custom_ops: Vec<Ident>,
    extra_query_types: Vec<Ident>,
    extra_mutation_types: Vec<Ident>,
    extra_subscription_types: Vec<Ident>,
    described_query_types: Vec<Ident>,
    described_mutation_types: Vec<Ident>,
    described_subscription_types: Vec<Ident>,
    semantic_custom_operations: Vec<Ident>,
    generated_mutation_allowlist: Vec<Ident>,
    generated_mutation_denylist: Vec<Ident>,
    generated_subscription_allowlist: Vec<Ident>,
    generated_subscription_denylist: Vec<Ident>,
}

impl Parse for ComposeSchemaRootsArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut auth = None;
        let mut require_policies = None;
        let mut max_page_limit = None;
        let mut client_metadata = None;
        let mut federation = None;
        let mut semantic_types = None;
        let mut root_sets: Option<(Vec<RootSetSpec>, Span)> = None;

        while !input.is_empty() {
            let label: Ident = input.parse()?;
            input.parse::<Token![:]>()?;
            if label == "auth" {
                reject_duplicate(&auth, &label)?;
                let lit: syn::LitStr = input.parse()?;
                let value = lit.value();
                validate_resolver_auth_mode(&value, lit.span())?;
                auth = Some(value);
            } else if label == "require_policies" {
                reject_duplicate(&require_policies, &label)?;
                let lit: syn::LitBool = input.parse()?;
                require_policies = Some(lit.value);
            } else if label == "max_page_limit" {
                reject_duplicate(&max_page_limit, &label)?;
                max_page_limit = Some(parse_max_page_limit(input)?);
            } else if label == "client_metadata" {
                reject_duplicate(&client_metadata, &label)?;
                let lit: syn::LitBool = input.parse()?;
                client_metadata = Some(lit.value);
            } else if label == "federation" {
                reject_duplicate(&federation, &label)?;
                let lit: syn::LitBool = input.parse()?;
                federation = Some(lit.value);
            } else if label == "semantic_types" {
                reject_duplicate(&semantic_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                semantic_types = Some(parse_ident_list(&content)?);
            } else if label == "root_sets" {
                reject_duplicate(&root_sets, &label)?;
                let content;
                syn::braced!(content in input);
                let parsed = parse_root_sets(&content)?;
                root_sets = Some((parsed, label.span()));
            } else {
                return Err(syn::Error::new(
                    label.span(),
                    "compose_schema_roots!: expected one of `auth`, `require_policies`, \
                     `max_page_limit`, `client_metadata`, `federation`, `semantic_types`, or \
                     `root_sets`",
                ));
            }

            if input.is_empty() {
                break;
            }
            input.parse::<Token![,]>()?;
        }

        let (root_sets, root_sets_span) = root_sets.ok_or_else(|| {
            syn::Error::new(
                Span::mixed_site(),
                "compose_schema_roots!: expected `root_sets: { ... }`",
            )
        })?;
        if root_sets.len() < 2 {
            return Err(syn::Error::new(
                root_sets_span,
                "compose_schema_roots! requires at least two root sets; for a single root set, \
                 use `schema_roots!` instead",
            ));
        }

        Ok(ComposeSchemaRootsArgs {
            auth,
            require_policies: require_policies.unwrap_or(false),
            max_page_limit,
            client_metadata: client_metadata.unwrap_or(false),
            federation: federation.unwrap_or(false),
            semantic_types: semantic_types.unwrap_or_default(),
            root_sets,
        })
    }
}

fn parse_root_sets(content: ParseStream) -> syn::Result<Vec<RootSetSpec>> {
    let mut sets = Vec::new();
    let mut seen_labels = BTreeSet::new();

    while !content.is_empty() {
        let label: Ident = content.parse()?;
        let label_str = label.to_string();
        if !is_valid_snake_case_label(&label_str) {
            return Err(syn::Error::new(
                label.span(),
                format!(
                    "compose_schema_roots!: root set label `{label_str}` must be a lowercase \
                     `snake_case` identifier"
                ),
            ));
        }
        if is_reserved_set_label(&label_str) {
            return Err(syn::Error::new(
                label.span(),
                format!(
                    "compose_schema_roots!: root set label `{label_str}` conflicts with a \
                     reserved generated item name"
                ),
            ));
        }
        if !seen_labels.insert(label_str.clone()) {
            return Err(syn::Error::new(
                label.span(),
                format!("compose_schema_roots!: duplicate root set label `{label_str}`"),
            ));
        }
        content.parse::<Token![:]>()?;
        let block;
        syn::braced!(block in content);
        sets.push(parse_root_set_spec(label, &block)?);

        if content.is_empty() {
            break;
        }
        content.parse::<Token![,]>()?;
    }

    Ok(sets)
}

fn parse_root_set_spec(set_label: Ident, input: ParseStream) -> syn::Result<RootSetSpec> {
    let set_name = set_label.to_string();
    let mut backend = None;
    let mut source_label: Option<syn::LitStr> = None;
    let mut schema_policy = None;
    let mut generated_mutations = None;
    let mut generated_subscriptions = None;
    let mut entities = None;
    let mut query_custom_ops = None;
    let mut extra_query_types = None;
    let mut extra_mutation_types = None;
    let mut extra_subscription_types = None;
    let mut described_query_types = None;
    let mut described_mutation_types = None;
    let mut described_subscription_types = None;
    let mut semantic_custom_operations = None;
    let mut generated_mutation_allowlist = None;
    let mut generated_mutation_allowlist_span = None;
    let mut generated_mutation_denylist = None;
    let mut generated_mutation_denylist_span = None;
    let mut generated_subscription_allowlist = None;
    let mut generated_subscription_allowlist_span = None;
    let mut generated_subscription_denylist = None;
    let mut generated_subscription_denylist_span = None;

    while !input.is_empty() {
        let key: Ident = input.parse()?;
        input.parse::<Token![:]>()?;
        if key == "backend" {
            reject_duplicate(&backend, &key)?;
            backend = Some(input.parse()?);
        } else if key == "source_label" {
            reject_duplicate(&source_label, &key)?;
            let lit: syn::LitStr = input.parse()?;
            let value = lit.value();
            if value.trim().is_empty() || value.trim() != value {
                return Err(syn::Error::new(
                    lit.span(),
                    format!(
                        "compose_schema_roots!: root set `{set_name}` source_label must be \
                         non-empty, with no leading or trailing whitespace"
                    ),
                ));
            }
            source_label = Some(lit);
        } else if key == "schema_policy" {
            reject_duplicate(&schema_policy, &key)?;
            let lit: syn::LitStr = input.parse()?;
            let value = lit.value();
            validate_schema_policy(&value, lit.span())?;
            schema_policy = Some(value);
        } else if key == "generated_mutations" {
            reject_duplicate(&generated_mutations, &key)?;
            let lit: syn::LitStr = input.parse()?;
            generated_mutations = Some((
                GeneratedRootExposure::parse("generated_mutations", lit)?,
                key.span(),
            ));
        } else if key == "generated_subscriptions" {
            reject_duplicate(&generated_subscriptions, &key)?;
            let lit: syn::LitStr = input.parse()?;
            generated_subscriptions = Some((
                GeneratedRootExposure::parse("generated_subscriptions", lit)?,
                key.span(),
            ));
        } else if key == "entities" {
            reject_duplicate(&entities, &key)?;
            let content;
            syn::bracketed!(content in input);
            entities = Some((parse_ident_list(&content)?, key.span()));
        } else if key == "query_custom_ops" {
            reject_duplicate(&query_custom_ops, &key)?;
            let content;
            syn::bracketed!(content in input);
            query_custom_ops = Some(parse_ident_list(&content)?);
        } else if key == "extra_query_types" {
            reject_duplicate(&extra_query_types, &key)?;
            let content;
            syn::bracketed!(content in input);
            extra_query_types = Some(parse_ident_list(&content)?);
        } else if key == "extra_mutation_types" {
            reject_duplicate(&extra_mutation_types, &key)?;
            let content;
            syn::bracketed!(content in input);
            extra_mutation_types = Some(parse_ident_list(&content)?);
        } else if key == "extra_subscription_types" {
            reject_duplicate(&extra_subscription_types, &key)?;
            let content;
            syn::bracketed!(content in input);
            extra_subscription_types = Some(parse_ident_list(&content)?);
        } else if key == "described_query_types" {
            reject_duplicate(&described_query_types, &key)?;
            let content;
            syn::bracketed!(content in input);
            described_query_types = Some(parse_ident_list(&content)?);
        } else if key == "described_mutation_types" {
            reject_duplicate(&described_mutation_types, &key)?;
            let content;
            syn::bracketed!(content in input);
            described_mutation_types = Some(parse_ident_list(&content)?);
        } else if key == "described_subscription_types" {
            reject_duplicate(&described_subscription_types, &key)?;
            let content;
            syn::bracketed!(content in input);
            described_subscription_types = Some(parse_ident_list(&content)?);
        } else if key == "semantic_custom_operations" {
            reject_duplicate(&semantic_custom_operations, &key)?;
            let content;
            syn::bracketed!(content in input);
            semantic_custom_operations = Some(parse_ident_list(&content)?);
        } else if key == "generated_mutation_allowlist" {
            reject_duplicate(&generated_mutation_allowlist, &key)?;
            let content;
            syn::bracketed!(content in input);
            generated_mutation_allowlist = Some(parse_ident_list(&content)?);
            generated_mutation_allowlist_span = Some(key.span());
        } else if key == "generated_mutation_denylist" {
            reject_duplicate(&generated_mutation_denylist, &key)?;
            let content;
            syn::bracketed!(content in input);
            generated_mutation_denylist = Some(parse_ident_list(&content)?);
            generated_mutation_denylist_span = Some(key.span());
        } else if key == "generated_subscription_allowlist" {
            reject_duplicate(&generated_subscription_allowlist, &key)?;
            let content;
            syn::bracketed!(content in input);
            generated_subscription_allowlist = Some(parse_ident_list(&content)?);
            generated_subscription_allowlist_span = Some(key.span());
        } else if key == "generated_subscription_denylist" {
            reject_duplicate(&generated_subscription_denylist, &key)?;
            let content;
            syn::bracketed!(content in input);
            generated_subscription_denylist = Some(parse_ident_list(&content)?);
            generated_subscription_denylist_span = Some(key.span());
        } else {
            return Err(syn::Error::new(
                key.span(),
                format!(
                    "compose_schema_roots!: unknown key `{key}` in root set `{set_name}`; \
                     expected one of `backend`, `source_label`, `schema_policy`, \
                     `generated_mutations`, \
                     `generated_subscriptions`, `generated_mutation_allowlist`, \
                     `generated_mutation_denylist`, `generated_subscription_allowlist`, \
                     `generated_subscription_denylist`, `entities`, `query_custom_ops`, \
                     `extra_query_types`, `described_query_types`, `extra_mutation_types`, \
                     `described_mutation_types`, `extra_subscription_types`, \
                     `described_subscription_types`, or `semantic_custom_operations`"
                ),
            ));
        }

        if input.is_empty() {
            break;
        }
        input.parse::<Token![,]>()?;
    }

    let backend = backend.ok_or_else(|| {
        syn::Error::new(
            set_label.span(),
            format!(
                "compose_schema_roots!: root set `{set_name}` requires `backend: \"sqlite\" | \"postgres\" | \"mssql\"`"
            ),
        )
    })?;
    let schema_policy = schema_policy.ok_or_else(|| {
        syn::Error::new(
            set_label.span(),
            format!(
                "compose_schema_roots!: root set `{set_name}` requires `schema_policy: \"...\"`"
            ),
        )
    })?;
    let (generated_mutations, generated_mutations_span) = generated_mutations.ok_or_else(|| {
        syn::Error::new(
            set_label.span(),
            format!(
                "compose_schema_roots!: root set `{set_name}` requires \
                 `generated_mutations: \"all\" | \"none\" | \"allowlist\" | \"denylist\"`"
            ),
        )
    })?;
    let (generated_subscriptions, generated_subscriptions_span) = generated_subscriptions
        .ok_or_else(|| {
            syn::Error::new(
                set_label.span(),
                format!(
                    "compose_schema_roots!: root set `{set_name}` requires \
                     `generated_subscriptions: \"all\" | \"none\" | \"allowlist\" | \"denylist\"`"
                ),
            )
        })?;
    let (entities, entities_span) = entities.ok_or_else(|| {
        syn::Error::new(
            set_label.span(),
            format!("compose_schema_roots!: root set `{set_name}` requires `entities: [...]`"),
        )
    })?;
    if entities.is_empty() {
        return Err(syn::Error::new(
            entities_span,
            format!(
                "compose_schema_roots!: root set `{set_name}` requires a non-empty `entities` list"
            ),
        ));
    }

    let query_custom_ops = query_custom_ops.unwrap_or_default();
    let extra_query_types = extra_query_types.unwrap_or_default();
    let extra_mutation_types = extra_mutation_types.unwrap_or_default();
    let extra_subscription_types = extra_subscription_types.unwrap_or_default();
    let described_query_types = described_query_types.unwrap_or_default();
    let described_mutation_types = described_mutation_types.unwrap_or_default();
    let described_subscription_types = described_subscription_types.unwrap_or_default();
    let semantic_custom_operations = semantic_custom_operations.unwrap_or_default();

    let allowlist_present = generated_mutation_allowlist.is_some();
    let denylist_present = generated_mutation_denylist.is_some();
    let generated_mutation_allowlist = generated_mutation_allowlist.unwrap_or_default();
    let generated_mutation_denylist = generated_mutation_denylist.unwrap_or_default();

    if generated_mutations != GeneratedRootExposure::Allowlist && allowlist_present {
        return Err(syn::Error::new(
            generated_mutation_allowlist_span.unwrap_or(generated_mutations_span),
            "`generated_mutation_allowlist` requires `generated_mutations: \"allowlist\"`",
        ));
    }
    if generated_mutations != GeneratedRootExposure::Denylist && denylist_present {
        return Err(syn::Error::new(
            generated_mutation_denylist_span.unwrap_or(generated_mutations_span),
            "`generated_mutation_denylist` requires `generated_mutations: \"denylist\"`",
        ));
    }
    if generated_mutations == GeneratedRootExposure::Allowlist
        && generated_mutation_allowlist.is_empty()
    {
        return Err(syn::Error::new(
            generated_mutations_span,
            "`generated_mutations: \"allowlist\"` requires a non-empty `generated_mutation_allowlist`",
        ));
    }
    if generated_mutations == GeneratedRootExposure::Denylist
        && generated_mutation_denylist.is_empty()
    {
        return Err(syn::Error::new(
            generated_mutations_span,
            "`generated_mutations: \"denylist\"` requires a non-empty `generated_mutation_denylist`",
        ));
    }

    let sub_allowlist_present = generated_subscription_allowlist.is_some();
    let sub_denylist_present = generated_subscription_denylist.is_some();
    let generated_subscription_allowlist = generated_subscription_allowlist.unwrap_or_default();
    let generated_subscription_denylist = generated_subscription_denylist.unwrap_or_default();

    if generated_subscriptions != GeneratedRootExposure::Allowlist && sub_allowlist_present {
        return Err(syn::Error::new(
            generated_subscription_allowlist_span.unwrap_or(generated_subscriptions_span),
            "`generated_subscription_allowlist` requires `generated_subscriptions: \"allowlist\"`",
        ));
    }
    if generated_subscriptions != GeneratedRootExposure::Denylist && sub_denylist_present {
        return Err(syn::Error::new(
            generated_subscription_denylist_span.unwrap_or(generated_subscriptions_span),
            "`generated_subscription_denylist` requires `generated_subscriptions: \"denylist\"`",
        ));
    }
    if generated_subscriptions == GeneratedRootExposure::Allowlist
        && generated_subscription_allowlist.is_empty()
    {
        return Err(syn::Error::new(
            generated_subscriptions_span,
            "`generated_subscriptions: \"allowlist\"` requires a non-empty `generated_subscription_allowlist`",
        ));
    }
    if generated_subscriptions == GeneratedRootExposure::Denylist
        && generated_subscription_denylist.is_empty()
    {
        return Err(syn::Error::new(
            generated_subscriptions_span,
            "`generated_subscriptions: \"denylist\"` requires a non-empty `generated_subscription_denylist`",
        ));
    }

    let entity_names: BTreeSet<String> = entities.iter().map(ToString::to_string).collect();
    let mut seen_mut_allowlist = BTreeSet::new();
    for entity in &generated_mutation_allowlist {
        if !seen_mut_allowlist.insert(entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                "duplicate `generated_mutation_allowlist` entry",
            ));
        }
        if !entity_names.contains(&entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                format!(
                    "`generated_mutation_allowlist` entries in root set `{set_name}` must also be \
                     listed in that set's `entities`"
                ),
            ));
        }
    }
    let mut seen_mut_denylist = BTreeSet::new();
    for entity in &generated_mutation_denylist {
        if !seen_mut_denylist.insert(entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                "duplicate `generated_mutation_denylist` entry",
            ));
        }
        if !entity_names.contains(&entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                format!(
                    "`generated_mutation_denylist` entries in root set `{set_name}` must also be \
                     listed in that set's `entities`"
                ),
            ));
        }
    }
    let mut seen_sub_allowlist = BTreeSet::new();
    for entity in &generated_subscription_allowlist {
        if !seen_sub_allowlist.insert(entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                "duplicate `generated_subscription_allowlist` entry",
            ));
        }
        if !entity_names.contains(&entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                format!(
                    "`generated_subscription_allowlist` entries in root set `{set_name}` must \
                     also be listed in that set's `entities`"
                ),
            ));
        }
    }
    let mut seen_sub_denylist = BTreeSet::new();
    for entity in &generated_subscription_denylist {
        if !seen_sub_denylist.insert(entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                "duplicate `generated_subscription_denylist` entry",
            ));
        }
        if !entity_names.contains(&entity.to_string()) {
            return Err(syn::Error::new(
                entity.span(),
                format!(
                    "`generated_subscription_denylist` entries in root set `{set_name}` must also \
                     be listed in that set's `entities`"
                ),
            ));
        }
    }

    let composed_custom_types = query_custom_ops
        .iter()
        .map(|entity| format!("{entity}CustomOperations"))
        .chain(extra_query_types.iter().map(ToString::to_string))
        .chain(extra_mutation_types.iter().map(ToString::to_string))
        .chain(extra_subscription_types.iter().map(ToString::to_string))
        .chain(described_query_types.iter().map(ToString::to_string))
        .chain(described_mutation_types.iter().map(ToString::to_string))
        .chain(described_subscription_types.iter().map(ToString::to_string))
        .collect::<BTreeSet<_>>();
    let described_types = described_query_types
        .iter()
        .chain(&described_mutation_types)
        .chain(&described_subscription_types)
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>();
    let legacy_extra_types = extra_query_types
        .iter()
        .chain(&extra_mutation_types)
        .chain(&extra_subscription_types)
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>();
    if described_types.len()
        != described_query_types.len()
            + described_mutation_types.len()
            + described_subscription_types.len()
    {
        return Err(syn::Error::new(
            set_label.span(),
            "a described custom root type may be composed exactly once",
        ));
    }
    if described_types
        .iter()
        .any(|described| legacy_extra_types.contains(described))
    {
        return Err(syn::Error::new(
            set_label.span(),
            "described custom roots must not be repeated in an extra root list",
        ));
    }
    let mut declared_semantic_roots = BTreeSet::new();
    for root in &semantic_custom_operations {
        if !declared_semantic_roots.insert(root.to_string()) {
            return Err(syn::Error::new(
                root.span(),
                "duplicate `semantic_custom_operations` entry",
            ));
        }
        if !composed_custom_types.contains(&root.to_string()) {
            return Err(syn::Error::new(
                root.span(),
                "`semantic_custom_operations` entries must also be composed through a custom root list",
            ));
        }
        if described_types.contains(&root.to_string()) {
            return Err(syn::Error::new(
                root.span(),
                "described custom roots supply semantic metadata automatically and must not be repeated in `semantic_custom_operations`",
            ));
        }
    }

    Ok(RootSetSpec {
        label: set_label,
        backend,
        source_label,
        schema_policy,
        generated_mutations,
        generated_mutations_span,
        generated_subscriptions,
        generated_subscriptions_span,
        entities,
        query_custom_ops,
        extra_query_types,
        extra_mutation_types,
        extra_subscription_types,
        described_query_types,
        described_mutation_types,
        described_subscription_types,
        semantic_custom_operations,
        generated_mutation_allowlist,
        generated_mutation_denylist,
        generated_subscription_allowlist,
        generated_subscription_denylist,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_err(tokens: proc_macro2::TokenStream) -> String {
        let parsed = syn::parse2::<ComposeSchemaRootsArgs>(tokens);
        match parsed.and_then(expand_planned) {
            Ok(_) => panic!("expected compose_schema_roots! to reject input"),
            Err(err) => err.to_string(),
        }
    }

    #[cfg(all(feature = "sqlite", feature = "mssql"))]
    fn expand_ok(tokens: proc_macro2::TokenStream) -> String {
        let parsed = syn::parse2::<ComposeSchemaRootsArgs>(tokens);
        match parsed.and_then(expand_planned) {
            Ok(stream) => stream.to_string(),
            Err(err) => panic!("expected compose_schema_roots! to accept input, got: {err}"),
        }
    }

    #[test]
    fn rejects_single_root_set() {
        let err = expand_err(quote! {
            root_sets: {
                only_one: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Item],
                },
            },
        });
        assert!(err.contains("at least two root sets"), "{err}");
        assert!(err.contains("schema_roots!"), "{err}");
    }

    #[test]
    fn rejects_empty_root_sets() {
        let err = expand_err(quote! {
            root_sets: {},
        });
        assert!(err.contains("at least two root sets"), "{err}");
    }

    #[test]
    fn rejects_duplicate_label() {
        let err = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer],
                },
                erp: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(err.contains("duplicate root set label `erp`"), "{err}");
    }

    #[test]
    fn rejects_non_snake_case_and_reserved_labels() {
        let err = expand_err(quote! {
            root_sets: {
                ErpSet: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(err.contains("snake_case"), "{err}");

        let reserved = expand_err(quote! {
            root_sets: {
                schema_builder: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(
            reserved.contains("reserved generated item name"),
            "{reserved}"
        );
    }

    #[test]
    fn rejects_missing_required_per_set_keys() {
        let missing_backend = expand_err(quote! {
            root_sets: {
                a: {
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [A],
                },
                b: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [B],
                },
            },
        });
        assert!(
            missing_backend.contains("requires `backend"),
            "{missing_backend}"
        );

        let missing_policy = expand_err(quote! {
            root_sets: {
                a: {
                    backend: "sqlite",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [A],
                },
                b: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [B],
                },
            },
        });
        assert!(
            missing_policy.contains("requires `schema_policy"),
            "{missing_policy}"
        );

        let missing_mut = expand_err(quote! {
            root_sets: {
                a: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_subscriptions: "none",
                    entities: [A],
                },
                b: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [B],
                },
            },
        });
        assert!(
            missing_mut.contains("requires `generated_mutations"),
            "{missing_mut}"
        );

        let missing_sub = expand_err(quote! {
            root_sets: {
                a: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    entities: [A],
                },
                b: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [B],
                },
            },
        });
        assert!(
            missing_sub.contains("requires `generated_subscriptions"),
            "{missing_sub}"
        );

        let empty_entities = expand_err(quote! {
            root_sets: {
                a: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [],
                },
                b: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [B],
                },
            },
        });
        assert!(
            empty_entities.contains("non-empty `entities`"),
            "{empty_entities}"
        );
    }

    #[test]
    fn rejects_allowlist_unknown_entity() {
        let err = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "allowlist",
                    generated_subscription_allowlist: [Customer],
                    entities: [PickerOption],
                },
            },
        });
        assert!(
            err.contains("must also be listed in that set's `entities`"),
            "{err}"
        );
    }

    #[cfg(feature = "sqlite")]
    fn two_sqlite_sets(
        first_label: Option<&str>,
        second_label: Option<&str>,
    ) -> proc_macro2::TokenStream {
        let first = first_label.map(|label| quote! { source_label: #label, });
        let second = second_label.map(|label| quote! { source_label: #label, });
        quote! {
            root_sets: {
                first: {
                    backend: "sqlite",
                    #first
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [A],
                },
                second: {
                    backend: "sqlite",
                    #second
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [B],
                },
            },
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn rejects_unlabeled_same_backend_root_sets() {
        for (first, second, missing) in [
            (None, None, "first"),
            (Some("first_source"), None, "second"),
            (None, Some("second_source"), "first"),
        ] {
            let err = expand_err(two_sqlite_sets(first, second));
            assert!(
                err.contains("share backend \"sqlite\"")
                    && err.contains(&format!("root set `{missing}` declares no `source_label`")),
                "{err}"
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn rejects_duplicate_and_blank_source_labels() {
        let duplicate = expand_err(two_sqlite_sets(Some("shared"), Some("shared")));
        assert!(
            duplicate
                .contains("root sets `first` and `second` both declare source_label \"shared\""),
            "{duplicate}"
        );
        for blank in ["", "  ", " padded"] {
            let err = expand_err(two_sqlite_sets(Some(blank), Some("second_source")));
            assert!(
                err.contains("root set `first` source_label must be non-empty"),
                "{blank:?}: {err}"
            );
        }
        let repeated = expand_err(quote! {
            root_sets: {
                first: {
                    backend: "sqlite",
                    source_label: "a",
                    source_label: "b",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [A],
                },
                second: {
                    backend: "sqlite",
                    source_label: "c",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [B],
                },
            },
        });
        assert!(repeated.contains("source_label"), "{repeated}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn labeled_same_backend_sets_bind_each_entity_to_its_own_handle() {
        let rendered =
            expand_tokens(two_sqlite_sets(Some("first_source"), Some("second_source"))).to_string();
        // No bare backend-typed handle is registered for a shared backend.
        assert!(
            !rendered.contains(". data (databases . first . clone ())"),
            "{rendered}"
        );
        assert!(
            !rendered.contains(". data (databases . second . clone ())"),
            "{rendered}"
        );
        assert!(rendered.contains("MultiSourceBackend"), "{rendered}");
        assert!(rendered.contains("EntityDatabase :: < A"), "{rendered}");
        assert!(rendered.contains("EntityDatabase :: < B"), "{rendered}");
        assert!(
            rendered.contains("RootSetDatabase :: < first :: RootSet >"),
            "{rendered}"
        );
        assert!(
            rendered.contains("RootSetDatabase :: < second :: RootSet >"),
            "{rendered}"
        );
        assert!(
            rendered.contains("admit_root_set_source :: < first :: RootSet >"),
            "{rendered}"
        );
        assert!(rendered.contains("\"first_source\""), "{rendered}");
        assert!(rendered.contains("\"second_source\""), "{rendered}");
        assert!(
            !rendered.contains("check_distinct_root_set_backends"),
            "{rendered}"
        );
    }

    #[cfg(all(feature = "sqlite", feature = "mssql"))]
    #[test]
    fn rejects_readonly_set_policy_violations_and_duplicate_entities() {
        let ro_mut = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "all",
                    generated_subscriptions: "none",
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(
            ro_mut.contains("must set `generated_mutations: \"none\"`"),
            "{ro_mut}"
        );

        let ro_sub_allowlist = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "allowlist",
                    generated_subscription_allowlist: [Customer],
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(ro_sub_allowlist.contains("#208"), "{ro_sub_allowlist}");

        let ro_sub_companion = expand_ok(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "all",
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(
            ro_sub_companion.contains("assert_root_set_readonly_changed_source")
                && ro_sub_companion.contains("Customer :: __GOM_TRUSTED_CHANGED_SOURCE"),
            "{ro_sub_companion}"
        );

        let ro_extra_mut = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    extra_mutation_types: [CustomMut],
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(
            ro_extra_mut.contains("mutation custom root types"),
            "{ro_extra_mut}"
        );

        let ro_desc_sub = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    described_subscription_types: [CustomSub],
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        assert!(
            ro_desc_sub.contains("subscription custom root types"),
            "{ro_desc_sub}"
        );

        let dup_entity = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [SharedEntity],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [SharedEntity],
                },
            },
        });
        assert!(
            dup_entity.contains("listed in both root set `erp` and root set `picker`"),
            "{dup_entity}"
        );

        let dup_custom = expand_err(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    extra_query_types: [SharedQuery],
                    entities: [Customer],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    extra_query_types: [SharedQuery],
                    entities: [PickerOption],
                },
            },
        });
        assert!(
            dup_custom.contains("custom root `SharedQuery` is listed in both"),
            "{dup_custom}"
        );
    }

    #[cfg(all(feature = "sqlite", feature = "mssql"))]
    #[test]
    fn expands_valid_mixed_mssql_sqlite_composition_cleanly() {
        let tokens = expand_tokens(quote! {
            auth: "required",
            require_policies: true,
            max_page_limit: 200,
            client_metadata: true,
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer, Item, Order],
                },
                picker: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "allowlist",
                    generated_subscription_allowlist: [PickerFreshness],
                    entities: [PickerOption, PickerOptionGroup, PickerFreshness],
                },
            },
        });
        let file: syn::File = syn::parse2(tokens.clone()).expect("valid Rust file");
        let rendered = tokens.to_string();
        assert!(rendered.contains("pub struct RootSetDatabases"));
        assert!(rendered.contains("pub const GRAPHQL_ORM_ROOT_SETS"));
        assert!(
            rendered.contains(
                "pub type MutationRoot = :: graphql_orm :: async_graphql :: EmptyMutation"
            )
        );
        assert!(rendered.contains("pub mod erp"));
        assert!(rendered.contains("pub mod picker"));
        // erp is read-only MSSQL: must omit schema_target & backup_entities.
        let erp_mod = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(m) if m.ident == "erp" => Some(m),
                _ => None,
            })
            .expect("erp module emitted");
        let erp_str = quote!(#erp_mod).to_string();
        assert!(!erp_str.contains("graphql_orm_schema_target"));
        assert!(!erp_str.contains("graphql_orm_backup_entities"));
        assert!(erp_str.contains("graphql_orm_schema_snapshot"));

        // picker is managed SQLite: emits schema_target & backup_entities.
        let picker_mod = file
            .items
            .iter()
            .find_map(|item| match item {
                syn::Item::Mod(m) if m.ident == "picker" => Some(m),
                _ => None,
            })
            .expect("picker module emitted");
        let picker_str = quote!(#picker_mod).to_string();
        assert!(picker_str.contains("graphql_orm_schema_target"));
        assert!(picker_str.contains("graphql_orm_backup_entities"));
        assert!(picker_str.contains("graphql_orm_schema_snapshot"));

        // Top-level must NOT emit single-dialect/single-owner items.
        let top_level_idents: Vec<String> = file
            .items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Fn(f) => Some(f.sig.ident.to_string()),
                syn::Item::Const(c) => Some(c.ident.to_string()),
                _ => None,
            })
            .collect();
        assert!(!top_level_idents.contains(&"GRAPHQL_ORM_SCHEMA_POLICY".to_string()));
        assert!(!top_level_idents.contains(&"graphql_orm_entity_metadata".to_string()));
        assert!(!top_level_idents.contains(&"graphql_orm_schema_snapshot".to_string()));
        assert!(!top_level_idents.contains(&"graphql_orm_schema_target".to_string()));
        assert!(!top_level_idents.contains(&"graphql_orm_backup_entities".to_string()));
    }

    #[cfg(all(feature = "sqlite", feature = "mssql"))]
    #[test]
    fn owned_schema_helpers_omitted_for_external_writable_and_emitted_for_owned_policies() {
        for (sqlite_policy, expect_helpers) in [
            ("managed", true),
            ("plan_only", true),
            ("validate_only", true),
            ("external_writable", false),
        ] {
            let tokens = expand_tokens(quote! {
                root_sets: {
                    erp: {
                        backend: "mssql",
                        schema_policy: "external_read_only",
                        generated_mutations: "none",
                        generated_subscriptions: "none",
                        entities: [Customer],
                    },
                    local: {
                        backend: "sqlite",
                        schema_policy: #sqlite_policy,
                        generated_mutations: "none",
                        generated_subscriptions: "none",
                        entities: [PickerOption],
                    },
                },
            });
            let file: syn::File = syn::parse2(tokens).expect("valid Rust file");
            let local_mod = file
                .items
                .iter()
                .find_map(|item| match item {
                    syn::Item::Mod(m) if m.ident == "local" => Some(m),
                    _ => None,
                })
                .expect("local module emitted");
            let local_str = quote!(#local_mod).to_string();
            assert_eq!(
                local_str.contains("graphql_orm_schema_target"),
                expect_helpers,
                "schema_policy={sqlite_policy}"
            );
            assert_eq!(
                local_str.contains("graphql_orm_backup_entities"),
                expect_helpers,
                "schema_policy={sqlite_policy}"
            );
            assert!(
                local_str.contains("graphql_orm_schema_snapshot"),
                "schema_policy={sqlite_policy}"
            );
        }
    }

    #[cfg(all(feature = "sqlite", feature = "mssql"))]
    #[test]
    fn mssql_read_only_and_writable_sets_share_one_schema() {
        let tokens = expand_tokens(quote! {
            root_sets: {
                erp_read: {
                    backend: "mssql",
                    source_label: "erp_read",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer, Item],
                },
                erp_write: {
                    backend: "mssql",
                    source_label: "erp_write",
                    schema_policy: "external_writable",
                    generated_mutations: "all",
                    generated_subscriptions: "none",
                    entities: [StockMovement],
                },
                cache: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        });
        syn::parse2::<syn::File>(tokens.clone()).expect("valid Rust file");
        let rendered = tokens.to_string();
        assert!(
            !rendered.contains(". data (databases . erp_read . clone ())"),
            "{rendered}"
        );
        assert!(
            !rendered.contains(". data (databases . erp_write . clone ())"),
            "{rendered}"
        );
        // The SQLite set is alone on its backend and keeps the bare handle.
        assert!(
            rendered.contains(". data (databases . cache . clone ())"),
            "{rendered}"
        );
        assert!(
            rendered.contains("MultiSourceBackend :: < :: graphql_orm :: MssqlBackend >"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("MultiSourceBackend :: < :: graphql_orm :: SqliteBackend >"),
            "{rendered}"
        );
        assert!(
            rendered.contains("EntityDatabase :: < Customer"),
            "{rendered}"
        );
        assert!(
            rendered.contains("EntityDatabase :: < StockMovement"),
            "{rendered}"
        );
        assert!(
            !rendered.contains("EntityDatabase :: < PickerOption"),
            "{rendered}"
        );
    }

    #[cfg(all(feature = "sqlite", feature = "mssql"))]
    #[test]
    fn distinct_backend_composition_keeps_bare_handles() {
        let rendered = expand_tokens(quote! {
            root_sets: {
                erp: {
                    backend: "mssql",
                    schema_policy: "external_read_only",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [Customer],
                },
                cache: {
                    backend: "sqlite",
                    schema_policy: "managed",
                    generated_mutations: "none",
                    generated_subscriptions: "none",
                    entities: [PickerOption],
                },
            },
        })
        .to_string();
        assert!(
            rendered.contains(". data (databases . erp . clone ())"),
            "{rendered}"
        );
        assert!(
            rendered.contains(". data (databases . cache . clone ())"),
            "{rendered}"
        );
        assert!(!rendered.contains("MultiSourceBackend"), "{rendered}");
        assert!(!rendered.contains("EntityDatabase"), "{rendered}");
    }
}
