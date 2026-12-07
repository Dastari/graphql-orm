use super::*;
use crate::backend::{BackendKind, backend_dialect_expr, backend_marker_tokens, resolve_backend};
use crate::entity::{
    resolver_auth_mode_value_tokens, schema_policy_tokens, validate_resolver_auth_mode,
    validate_schema_policy,
};

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let args = match syn::parse::<SchemaRootsArgs>(input) {
        Ok(args) => args,
        Err(err) => return err.to_compile_error().into(),
    };

    let query_custom_ops = &args.query_custom_ops;
    let entities = &args.entities;
    let backend = match resolve_backend(
        args.backend.as_ref(),
        proc_macro2::Span::mixed_site(),
        "schema_roots!",
    ) {
        Ok(backend) => backend,
        Err(err) => return err.to_compile_error().into(),
    };
    let backend_marker = backend_marker_tokens(backend);
    let backend_dialect = backend_dialect_expr(backend);
    let span = proc_macro2::Span::mixed_site();
    if cfg!(any(
        all(feature = "sqlite", feature = "postgres"),
        all(feature = "sqlite", feature = "mssql"),
        all(feature = "postgres", feature = "mssql")
    )) && args.schema_policy.is_none()
    {
        return quote! {
            compile_error!("schema_roots! requires `schema_policy: \"...\"` when multiple graphql-orm backend features are enabled");
        }
        .into();
    }
    // Opt-in review gate: every listed entity must record a policy decision
    // in its declaration. A const assertion names the entity that has none.
    let policy_decision_checks = if args.require_policies {
        let checks = entities.iter().map(|entity| {
            let message = format!(
                "schema_roots! `require_policies: true`: entity `{entity}` declares no policy decision; add `read_policy` or `write_policy` to its entity attribute, or mark it deliberately open with `policy = \"open\"` (or public with `auth = \"none\"`)"
            );
            quote! {
                const _: () = ::std::assert!(
                    <#entity as ::graphql_orm::graphql::orm::Entity>::POLICY_DECISION_DECLARED,
                    #message
                );
            }
        });
        quote! { #(#checks)* }
    } else {
        quote! {}
    };
    let schema_policy_const = schema_policy_tokens(args.schema_policy.as_deref());
    let schema_auth_data = match args.auth.as_deref() {
        Some(auth) => match resolver_auth_mode_value_tokens(auth, span) {
            Ok(schema_auth_mode) => quote! {
                let builder = builder.data(::graphql_orm::graphql::auth::ResolverAuthConfig::new(
                    #schema_auth_mode
                ));
            },
            Err(err) => return err.to_compile_error().into(),
        },
        None => quote! {},
    };
    // A subgraph whose only Federation participation is an unresolvable stub
    // has no generated key, so async-graphql never enables federation by
    // itself. This opt-in adds `_service` and the federation SDL export that
    // composition needs.
    let federation_enable = if args.federation {
        quote! { let builder = builder.enable_federation(); }
    } else {
        quote! {}
    };
    let schema_policy_read_only =
        matches!(args.schema_policy.as_deref(), Some("external_read_only"));
    let backend_writable =
        backend != BackendKind::Mssql || args.schema_policy.as_deref() == Some("external_writable");

    let custom_op_types: Vec<proc_macro2::TokenStream> = query_custom_ops
        .iter()
        .map(|entity| {
            let name = quote::format_ident!("{}CustomOperations", entity, span = span);
            quote! { #name }
        })
        .chain(
            args.extra_query_types
                .iter()
                .map(|entity| quote! { #entity }),
        )
        .chain(
            args.described_query_types
                .iter()
                .map(|entity| quote! { #entity }),
        )
        .collect();
    let query_types: Vec<proc_macro2::TokenStream> = entities
        .iter()
        .map(|entity| {
            let name = quote::format_ident!("{}Queries", entity, span = span);
            quote! { #name }
        })
        .collect();

    let extra_mutation_type_streams: Vec<proc_macro2::TokenStream> = args
        .extra_mutation_types
        .iter()
        .chain(&args.described_mutation_types)
        .map(|entity| quote! { #entity })
        .collect();
    let mutation_custom_ops = if extra_mutation_type_streams.is_empty() {
        None
    } else {
        Some(extra_mutation_type_streams.as_slice())
    };
    let generated_mutation_allowlist: std::collections::BTreeSet<String> = args
        .generated_mutation_allowlist
        .iter()
        .map(ToString::to_string)
        .collect();
    let generated_mutation_denylist: std::collections::BTreeSet<String> = args
        .generated_mutation_denylist
        .iter()
        .map(ToString::to_string)
        .collect();
    let generated_mutation_is_exposed = |entity: &Ident| {
        if !backend_writable || schema_policy_read_only {
            return false;
        }
        match args.generated_mutations {
            GeneratedRootExposure::All => true,
            GeneratedRootExposure::None => false,
            GeneratedRootExposure::Allowlist => {
                generated_mutation_allowlist.contains(&entity.to_string())
            }
            GeneratedRootExposure::Denylist => {
                !generated_mutation_denylist.contains(&entity.to_string())
            }
        }
    };
    let generated_subscription_allowlist: std::collections::BTreeSet<String> = args
        .generated_subscription_allowlist
        .iter()
        .map(ToString::to_string)
        .collect();
    let generated_subscription_denylist: std::collections::BTreeSet<String> = args
        .generated_subscription_denylist
        .iter()
        .map(ToString::to_string)
        .collect();
    let generated_subscription_is_exposed = |entity: &Ident| match args.generated_subscriptions {
        GeneratedRootExposure::All => true,
        GeneratedRootExposure::None => false,
        GeneratedRootExposure::Allowlist => {
            generated_subscription_allowlist.contains(&entity.to_string())
        }
        GeneratedRootExposure::Denylist => {
            !generated_subscription_denylist.contains(&entity.to_string())
        }
    };
    let subscription_allowlist_checks = args.generated_subscription_allowlist.iter().map(|entity| {
        let message = format!(
            "schema_roots!: `{entity}` is listed in `generated_subscription_allowlist` but declares `subscriptions = false`"
        );
        quote! {
            const _: () = ::std::assert!(
                !#entity::__GOM_SUBSCRIPTIONS_OPTED_OUT,
                #message
            );
        }
    });
    let subscription_allowlist_checks = quote! { #(#subscription_allowlist_checks)* };
    let mutation_types: Vec<proc_macro2::TokenStream> = entities
        .iter()
        .filter(|entity| generated_mutation_is_exposed(entity))
        .map(|entity| {
            let name = quote::format_ident!("{}Mutations", entity, span = span);
            quote! { #name }
        })
        .collect();
    let operation_metadata_groups = entities
        .iter()
        .map(|entity| {
            let mutations_exposed = generated_mutation_is_exposed(entity);
            let subscriptions_exposed = generated_subscription_is_exposed(entity);
            quote! {
                (
                    <#entity as ::graphql_orm::graphql::orm::GraphqlOperationMetadata>
                        ::generated_graphql_operations(),
                    #mutations_exposed,
                    #subscriptions_exposed,
                )
            }
        })
        .collect::<Vec<_>>();
    // The schema's maximum page limit is fixed at compile time: the declared
    // `max_page_limit`, or the default of 100. The catalogue's pageable
    // relationship lists publish it, the `Database` is checked against it
    // when the schema is built, and it bounds the relation complexity
    // estimate.
    let declared_page_maximum = args.max_page_limit.unwrap_or(100);
    let page_maximum_const = quote! {
        /// The maximum page limit of this schema: the one declared with
        /// `schema_roots!(max_page_limit: ...)`, or 100. The semantic
        /// catalogue publishes it, and the schema refuses a `Database`
        /// configured with a different one.
        pub const GRAPHQL_ORM_MAX_PAGE_LIMIT: ::std::option::Option<u32> =
            ::std::option::Option::Some(#declared_page_maximum);
    };
    let page_maximum_check = quote! {
        ::graphql_orm::graphql::orm::admit_declared_page_maximum(
            &database,
            GRAPHQL_ORM_MAX_PAGE_LIMIT,
        );
    };
    let semantic_entity_items = entities
        .iter()
        .map(|entity| {
            quote! {
                ::graphql_orm::graphql::orm::GraphqlSemanticEntitySource::of::<#entity>(
                    <#entity as ::graphql_orm::graphql::orm::Entity>
                        ::graphql_semantic_metadata()
                        .expect("GraphQLEntity must emit semantic metadata"),
                )
            }
        })
        .collect::<Vec<_>>();
    let semantic_type_items = args
        .semantic_types
        .iter()
        .map(|semantic_type| {
            quote! {
                ::graphql_orm::graphql::orm::GraphqlSemanticEntitySource::of::<#semantic_type>(
                    <#semantic_type as ::graphql_orm::graphql::orm::GraphqlSemanticObjectMetadata>
                        ::graphql_semantic_object(),
                )
            }
        })
        .collect::<Vec<_>>();
    let semantic_custom_operation_items = args
        .semantic_custom_operations
        .iter()
        .chain(&args.described_query_types)
        .chain(&args.described_mutation_types)
        .chain(&args.described_subscription_types)
        .map(|root| {
            quote! {
                <#root as ::graphql_orm::graphql::orm::GraphqlCustomOperationMetadata>
                    ::graphql_custom_operations()
                    .iter()
                    .cloned()
            }
        })
        .collect::<Vec<_>>();
    let described_result_type_items = args
        .described_query_types
        .iter()
        .chain(&args.described_mutation_types)
        .chain(&args.described_subscription_types)
        .map(|root| {
            quote! {
                <#root as ::graphql_orm::graphql::orm::GraphqlCustomOperationMetadata>
                    ::graphql_custom_result_type_sources()
            }
        })
        .collect::<Vec<_>>();
    let backend_name = backend.name();
    let interpretation_entities = entities
        .iter()
        .map(|entity| {
            quote! {
                ::graphql_orm::graphql::orm::InterpretationEntity::of::<#entity, #backend_marker>(
                    #entity::__GOM_INTERPRETATION_SOURCE,
                ).with_changed_replay(#entity::__GOM_CHANGED_REPLAY)
            }
        })
        .collect::<Vec<_>>();
    let client_metadata_helper = if args.client_metadata {
        let sources = entities.iter().map(|entity| {
            quote! {
                ::graphql_orm::graphql::orm::ClientEntitySource::of::<#entity, #backend_marker>(
                    #entity::__GOM_CHANGED_ROOT_NAME,
                    #entity::__GOM_CHANGED_STARTED_SIGNAL,
                ).with_changed_replay(#entity::__GOM_CHANGED_REPLAY)
            }
        });
        quote! {
            /// Returns the client-facing companion metadata of
            /// [`graphql_orm_semantic_catalog`]: the fields each generated
            /// `Changed` stream can carry, each declared lifetime field and
            /// each public relationship's key mapping. Export it at build
            /// time with `GraphqlClientMetadata::export_json`.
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
                        &[#(#sources),*],
                    )
                })
            }
        }
    } else {
        quote! {}
    };
    // The generated-output witness: an inherent function that only a
    // mounted generated relation object defines. Without it the local
    // fallback applies, and the entity has no generated relation resolver.
    let resolver_sources = entities.iter().map(|entity| {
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
    });
    let operation_catalog_helper = quote! {
        #client_metadata_helper

        /// Returns the resolver catalogue of [`graphql_orm_semantic_catalog`]:
        /// every generated relationship field this schema serves and every
        /// entity it resolves by a generated Federation key, which have no
        /// root coordinate and so appear in no operation catalogue.
        /// Handwritten resolvers are not listed. Coordinates are the names
        /// the schema registers. Export it at build time with
        /// `GraphqlResolverCatalog::export_json`.
        ///
        /// The document is descriptive. It names only public GraphQL
        /// identities, grants no resolver, field, row, database or provider
        /// authority, and changes no other catalogue or fingerprint.
        ///
        /// # Errors
        ///
        /// Returns an error when either underlying catalogue fails to compose,
        /// or when the resolver catalogue fails validation. For a repeated
        /// entity identity, `Error::source` gives the operation catalogue error.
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
        /// See `GraphqlResolverCatalog::compose_with_registrations` for the
        /// registration contract. The owner and target must be backed by their
        /// declared Rust types in the query root's registry. Each call validates
        /// the declarations against this schema.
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

        /// Returns this schema's interpretation fingerprint: a value that
        /// changes when a release may read existing cursors, keys or `NodeId`
        /// values differently, and stays the same across restarts and
        /// replicas otherwise. `salt` is an optional host value, such as a
        /// cursor-key version; only its SHA-256 enters the fingerprint.
        /// See `graphql_orm::graphql::orm::interpretation_fingerprint` for
        /// every input.
        pub fn graphql_orm_interpretation_fingerprint(
            salt: ::std::option::Option<&str>,
        ) -> ::std::string::String {
            ::graphql_orm::graphql::orm::interpretation_fingerprint(
                #backend_name,
                &[#(#interpretation_entities),*],
                salt,
            )
        }

        /// Returns deterministic generated resolver metadata for this schema root.
        ///
        /// The catalog resolves generated root exposure after mutation and
        /// read-only policy but is discovery metadata only; it does not
        /// authorize GraphQL execution.
        ///
        /// # Panics
        ///
        /// Panics on a repeated entity identity during catalogue composition at
        /// schema build, naming both Rust types.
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

        /// Returns the canonical public GraphQL semantic catalogue for this
        /// generated schema root.
        ///
        /// The catalogue is descriptive, fingerprinted metadata. It grants no
        /// resolver, field, row, database, or provider authority.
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

        /// The semantic catalogue, or the error its composition returned.
        /// Composed once; `graphql_orm_semantic_catalog` and the resolver
        /// catalogue share the result.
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
                let operation_catalog = __graphql_orm_try_operation_catalog().map_err(|&error| error)?;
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
    };

    // Reject, at compile time, a handwritten root field with the name of a
    // generated operation or of another handwritten root's field: a merged
    // root would serve only one of them.
    let root_field_sources = |constant: &str, exposed: &dyn Fn(&Ident) -> bool| {
        let constant = syn::Ident::new(constant, span);
        entities
            .iter()
            .filter(|entity| exposed(entity))
            .map(|entity| {
                quote! {
                    ::graphql_orm::graphql::orm::RootFieldSource {
                        owner: stringify!(#entity),
                        fields: #entity::#constant,
                    }
                }
            })
            .collect::<Vec<_>>()
    };
    let handwritten_sources = |roots: &[&proc_macro2::TokenStream]| {
        roots
            .iter()
            .map(|root| {
                quote! {
                    ::graphql_orm::graphql::orm::RootFieldSource {
                        owner: stringify!(#root),
                        fields: <#root as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>
                            ::ROOT_FIELD_NAMES,
                    }
                }
            })
            .collect::<Vec<_>>()
    };
    let generated_queries = root_field_sources("__GOM_QUERY_ROOT_FIELDS", &|_| true);
    let generated_mutations =
        root_field_sources("__GOM_MUTATION_ROOT_FIELDS", &generated_mutation_is_exposed);
    let generated_subscriptions = root_field_sources(
        "__GOM_SUBSCRIPTION_ROOT_FIELDS",
        &generated_subscription_is_exposed,
    );
    let non_empty_query_root_check = if custom_op_types.is_empty() && !entities.is_empty() {
        quote! {
            const _: () = ::std::assert!(
                ::graphql_orm::graphql::orm::has_generated_root_fields(&[#(#generated_queries),*]),
                "schema_roots!: every entity omits generated queries (`queries = false`) and no custom query root is composed; GraphQL schemas require at least one Query field"
            );
        }
    } else {
        quote! {}
    };
    let mutation_opt_outs = entities
        .iter()
        .filter(|entity| generated_mutation_is_exposed(entity))
        .map(|entity| quote! { #entity::__GOM_MUTATIONS_OPTED_OUT })
        .collect::<Vec<_>>();
    let subscription_opt_outs = entities
        .iter()
        .filter(|entity| generated_subscription_is_exposed(entity))
        .map(|entity| quote! { #entity::__GOM_SUBSCRIPTIONS_OPTED_OUT })
        .collect::<Vec<_>>();
    let exposed_subscription_entities: Vec<&Ident> = entities
        .iter()
        .filter(|entity| generated_subscription_is_exposed(entity))
        .collect();
    let handwritten_queries = handwritten_sources(&custom_op_types.iter().collect::<Vec<_>>());
    let handwritten_mutations =
        handwritten_sources(&extra_mutation_type_streams.iter().collect::<Vec<_>>());
    let described_subscription_streams = args
        .extra_subscription_types
        .iter()
        .chain(&args.described_subscription_types)
        .map(|root| quote! { #root })
        .collect::<Vec<_>>();
    let handwritten_subscriptions =
        handwritten_sources(&described_subscription_streams.iter().collect::<Vec<_>>());
    // The collision check trusts each handwritten root's declared field
    // names. When the schema is built, compare them with the fields the type
    // really exposes, so a manual declaration that omits one is refused.
    let handwritten_query_roots = &custom_op_types;
    let handwritten_mutation_roots = &extra_mutation_type_streams;
    let handwritten_subscription_roots = &described_subscription_streams;
    let root_field_declaration_check = quote! {
        #(
            ::graphql_orm::graphql::orm::assert_declared_object_root_fields::<#handwritten_query_roots>(
                stringify!(#handwritten_query_roots),
                <#handwritten_query_roots as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>::ROOT_FIELD_NAMES,
            );
        )*
        #(
            ::graphql_orm::graphql::orm::assert_declared_object_root_fields::<#handwritten_mutation_roots>(
                stringify!(#handwritten_mutation_roots),
                <#handwritten_mutation_roots as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>::ROOT_FIELD_NAMES,
            );
        )*
        #(
            ::graphql_orm::graphql::orm::assert_declared_subscription_root_fields::<#handwritten_subscription_roots>(
                stringify!(#handwritten_subscription_roots),
                <#handwritten_subscription_roots as ::graphql_orm::graphql::orm::GraphqlRootFieldNames>::ROOT_FIELD_NAMES,
            );
        )*
    };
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

    let extra_subscription_type_streams: Vec<proc_macro2::TokenStream> = args
        .extra_subscription_types
        .iter()
        .chain(&args.described_subscription_types)
        .map(|entity| quote! { #entity })
        .collect();
    let subscription_custom_ops = if extra_subscription_type_streams.is_empty() {
        None
    } else {
        Some(extra_subscription_type_streams.as_slice())
    };
    let subscription_types: Vec<proc_macro2::TokenStream> = entities
        .iter()
        .filter(|entity| generated_subscription_is_exposed(entity))
        .map(|entity| {
            let name = quote::format_ident!("{}Subscriptions", entity, span = span);
            quote! { #name }
        })
        .collect();

    let query_custom_chunk = if custom_op_types.is_empty() {
        None
    } else {
        Some(custom_op_types.as_slice())
    };
    let query_root = emit_chunked_merged(
        "Query",
        query_custom_chunk,
        &query_types,
        async_graphql_merged_object_derive(),
    );

    if !backend_writable || schema_policy_read_only {
        if !args.extra_mutation_types.is_empty() {
            return quote! {
                compile_error!("graphql-orm schema policy is read-only; extra mutation root types are not supported");
            }
            .into();
        }
        if !args.extra_subscription_types.is_empty() {
            return quote! {
                compile_error!("graphql-orm schema policy is read-only; extra subscription root types are not supported");
            }
            .into();
        }

        let schema_loader_data: Vec<proc_macro2::TokenStream> = entities
            .iter()
            .map(|entity| {
                quote! {
                    let builder = builder.data(
                        ::graphql_orm::async_graphql::dataloader::DataLoader::new(
                            ::graphql_orm::graphql::loaders::RelationLoader::<#entity, #backend_marker>::__generated(database.clone()),
                            ::graphql_orm::tokio::spawn,
                        )
                    );
                    // Federation entity resolvers batch their representations
                    // here. The loader is registered for every entity so that
                    // adding a key never changes the schema wiring.
                    let builder = builder.data(
                        ::graphql_orm::async_graphql::dataloader::DataLoader::new(
                            ::graphql_orm::graphql::loaders::FederationKeyLoader::<#entity, #backend_marker>::new(database.clone()),
                            ::graphql_orm::tokio::spawn,
                        )
                    );
                }
            })
            .collect();
        let entity_metadata_items: Vec<proc_macro2::TokenStream> = entities
            .iter()
            .map(|entity| {
                quote! {
                    <#entity as ::graphql_orm::graphql::orm::Entity>::metadata()
                }
            })
            .collect();
        let entity_rls_items: Vec<proc_macro2::TokenStream> = entities
            .iter()
            .map(|entity| {
                quote! {
                    <#entity as ::graphql_orm::graphql::orm::DatabaseRls>::rls_metadata()
                }
            })
            .collect();

        let readonly_subscription_root = if subscription_types.is_empty() {
            quote! { pub type SubscriptionRoot = ::graphql_orm::async_graphql::EmptySubscription; }
        } else {
            emit_chunked_merged(
                "Subscription",
                None,
                &subscription_types,
                quote! { ::graphql_orm::async_graphql::MergedSubscription },
            )
        };
        let (subscription_selection, subscription_schema_type) = select_schema_root(
            "Subscription",
            quote! { ::graphql_orm::async_graphql::EmptySubscription },
            &generated_subscriptions,
            &subscription_opt_outs,
            false,
        );
        return quote! {
            #policy_decision_checks
            #subscription_allowlist_checks
            #non_empty_query_root_check
            #query_root
            #operation_catalog_helper
            #root_field_collision_check

            pub type MutationRoot = ::graphql_orm::async_graphql::EmptyMutation;
            #readonly_subscription_root
            #subscription_selection
            pub type AppSchema = ::graphql_orm::async_graphql::Schema<QueryRoot, MutationRoot, #subscription_schema_type>;
            type __GomSchemaBuilder = ::graphql_orm::async_graphql::SchemaBuilder<QueryRoot, MutationRoot, #subscription_schema_type>;

            pub const GRAPHQL_ORM_SCHEMA_POLICY: ::core::option::Option<::graphql_orm::graphql::orm::SchemaPolicy> = #schema_policy_const;

            #page_maximum_const

            pub fn schema_builder(
                database: ::graphql_orm::db::Database<#backend_marker>,
            ) -> __GomSchemaBuilder {
                schema_builder_with_limits(
                    database,
                    ::graphql_orm::graphql::orm::SchemaLimits::default(),
                )
            }

            /// Build the schema, panicking if an exposed Keyset root's entity is
            /// declared `ReadVisibilityCapability::ResidualOnly` by the row policy.
            pub fn schema_builder_with_limits(
                database: ::graphql_orm::db::Database<#backend_marker>,
                limits: ::graphql_orm::graphql::orm::SchemaLimits,
            ) -> __GomSchemaBuilder {
                match try_schema_builder_with_limits(database, limits) {
                    ::core::result::Result::Ok(builder) => builder,
                    ::core::result::Result::Err(error) => panic!("{}", error),
                }
            }

            /// Build the schema.
            ///
            /// # Errors
            ///
            /// Returns an error for a repeated entity identity or a Keyset read-policy contradiction.
            ///
            /// # Panics
            ///
            /// Panics when a handwritten root exposes a field its
            /// `GraphqlRootFieldNames` declaration omits.
            pub fn try_schema_builder(
                database: ::graphql_orm::db::Database<#backend_marker>,
            ) -> ::std::result::Result<
                __GomSchemaBuilder,
                ::graphql_orm::graphql::orm::KeysetReadPolicyError,
            > {
                try_schema_builder_with_limits(
                    database,
                    ::graphql_orm::graphql::orm::SchemaLimits::default(),
                )
            }

            /// Build the schema with limits.
            ///
            /// # Errors
            ///
            /// Returns an error for a repeated entity identity or a Keyset read-policy contradiction.
            ///
            /// # Panics
            ///
            /// Panics when a handwritten root exposes a field its
            /// `GraphqlRootFieldNames` declaration omits.
            pub fn try_schema_builder_with_limits(
                database: ::graphql_orm::db::Database<#backend_marker>,
                limits: ::graphql_orm::graphql::orm::SchemaLimits,
            ) -> ::std::result::Result<
                __GomSchemaBuilder,
                ::graphql_orm::graphql::orm::KeysetReadPolicyError,
            > {
                let operation_catalog = __graphql_orm_try_operation_catalog().map_err(|&error| error)?;
                #root_field_declaration_check
                #page_maximum_check
                database.validate_keyset_read_policies(operation_catalog, &graphql_orm_entity_metadata())?;
                let builder = ::graphql_orm::async_graphql::Schema::build(
                    QueryRoot::default(),
                    ::graphql_orm::async_graphql::EmptyMutation,
                    ::std::default::Default::default(),
                )
                .data(database.clone())
            .data(::graphql_orm::graphql::orm::DeclaredPageMaximum(GRAPHQL_ORM_MAX_PAGE_LIMIT))
            .extension(::graphql_orm::graphql::orm::PageMaximumValidation)
            .extension(::graphql_orm::graphql::errors::UncodedCallbackMessages(
                database.exposes_uncoded_callback_messages(),
            ))
            .extension(::graphql_orm::graphql::input_validation::GeneratedInputValidation)
            .extension(::graphql_orm::graphql::subscriptions::GeneratedSubscriptionAdmission(
                ::std::iter::IntoIterator::into_iter(
                    &[#(#exposed_subscription_entities::__GOM_SUBSCRIPTION_ROOT_FIELDS),*] as &[&[&str]],
                ).flat_map(|fields| fields.iter().copied()).collect()
            ));
                let builder = limits.apply(builder);
                #federation_enable
                #schema_auth_data
                #(#schema_loader_data)*
                ::core::result::Result::Ok(builder)
            }

            pub fn graphql_orm_entity_metadata(
            ) -> ::std::vec::Vec<&'static ::graphql_orm::graphql::orm::EntityMetadata> {
                vec![
                    #(#entity_metadata_items),*
                ]
            }

            pub fn graphql_orm_backup_entities(
            ) -> ::std::vec::Vec<::graphql_orm::graphql::orm::EntityBackupDescriptor> {
                ::graphql_orm::graphql::orm::backup_descriptors_from_entities(
                    &graphql_orm_entity_metadata(),
                )
            }

            pub fn graphql_orm_schema_snapshot(
                migration_version: impl Into<String>,
            ) -> ::graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot {
                ::graphql_orm::graphql::orm::schema_snapshot_from_entities(
                    #backend_dialect,
                    migration_version,
                    &graphql_orm_entity_metadata(),
                )
            }

            pub fn graphql_orm_schema_target(
            ) -> ::graphql_orm::graphql::orm::SchemaTarget {
                ::graphql_orm::graphql::orm::SchemaTarget::from_entities(
                    &graphql_orm_entity_metadata(),
                    &[
                        #(#entity_rls_items),*
                    ],
                )
            }
        }
        .into();
    }

    let mutation_root = if mutation_custom_ops.is_none() && mutation_types.is_empty() {
        quote! { pub type MutationRoot = ::graphql_orm::async_graphql::EmptyMutation; }
    } else {
        emit_chunked_merged(
            "Mutation",
            mutation_custom_ops,
            &mutation_types,
            async_graphql_merged_object_derive(),
        )
    };
    let subscription_root = if subscription_custom_ops.is_none() && subscription_types.is_empty() {
        quote! { pub type SubscriptionRoot = ::graphql_orm::async_graphql::EmptySubscription; }
    } else {
        emit_chunked_merged(
            "Subscription",
            subscription_custom_ops,
            &subscription_types,
            quote! { ::graphql_orm::async_graphql::MergedSubscription },
        )
    };
    let (mutation_selection, mutation_schema_type) = select_schema_root(
        "Mutation",
        quote! { ::graphql_orm::async_graphql::EmptyMutation },
        &generated_mutations,
        &mutation_opt_outs,
        mutation_custom_ops.is_some(),
    );
    let (subscription_selection, subscription_schema_type) = select_schema_root(
        "Subscription",
        quote! { ::graphql_orm::async_graphql::EmptySubscription },
        &generated_subscriptions,
        &subscription_opt_outs,
        subscription_custom_ops.is_some(),
    );
    let schema_loader_data: Vec<proc_macro2::TokenStream> = entities
        .iter()
        .map(|entity| {
            quote! {
                let builder = builder.data(
                    ::graphql_orm::async_graphql::dataloader::DataLoader::new(
                    ::graphql_orm::graphql::loaders::RelationLoader::<#entity, #backend_marker>::__generated(database.clone()),
                        ::graphql_orm::tokio::spawn,
                    )
                );
                // Federation entity resolvers batch their representations here.
                // The loader is registered for every entity so that adding a
                // key never changes the schema wiring.
                let builder = builder.data(
                    ::graphql_orm::async_graphql::dataloader::DataLoader::new(
                        ::graphql_orm::graphql::loaders::FederationKeyLoader::<#entity, #backend_marker>::new(database.clone()),
                        ::graphql_orm::tokio::spawn,
                    )
                );
            }
        })
        .collect();
    let entity_metadata_items: Vec<proc_macro2::TokenStream> = entities
        .iter()
        .map(|entity| {
            quote! {
                <#entity as ::graphql_orm::graphql::orm::Entity>::metadata()
            }
        })
        .collect();
    let entity_rls_items: Vec<proc_macro2::TokenStream> = entities
        .iter()
        .map(|entity| {
            quote! {
                <#entity as ::graphql_orm::graphql::orm::DatabaseRls>::rls_metadata()
            }
        })
        .collect();

    quote! {
        #policy_decision_checks
        #subscription_allowlist_checks
        #non_empty_query_root_check
        #query_root
        #mutation_root
        #subscription_root
        #mutation_selection
        #subscription_selection
        #operation_catalog_helper
        #root_field_collision_check

        pub type AppSchema = ::graphql_orm::async_graphql::Schema<QueryRoot, #mutation_schema_type, #subscription_schema_type>;
        type __GomSchemaBuilder = ::graphql_orm::async_graphql::SchemaBuilder<QueryRoot, #mutation_schema_type, #subscription_schema_type>;

        pub const GRAPHQL_ORM_SCHEMA_POLICY: ::core::option::Option<::graphql_orm::graphql::orm::SchemaPolicy> = #schema_policy_const;

            #page_maximum_const

        pub fn schema_builder(
            database: ::graphql_orm::db::Database<#backend_marker>,
        ) -> __GomSchemaBuilder {
            schema_builder_with_limits(
                database,
                ::graphql_orm::graphql::orm::SchemaLimits::default(),
            )
        }

        /// Build the schema, panicking if an exposed Keyset root's entity is
        /// declared `ReadVisibilityCapability::ResidualOnly` by the row policy.
        pub fn schema_builder_with_limits(
            database: ::graphql_orm::db::Database<#backend_marker>,
            limits: ::graphql_orm::graphql::orm::SchemaLimits,
        ) -> __GomSchemaBuilder {
            match try_schema_builder_with_limits(database, limits) {
                ::core::result::Result::Ok(builder) => builder,
                ::core::result::Result::Err(error) => panic!("{}", error),
            }
        }

        /// Build the schema.
        ///
        /// # Errors
        ///
        /// Returns an error for a repeated entity identity or a Keyset read-policy contradiction.
        ///
        /// # Panics
        ///
        /// Panics when a handwritten root exposes a field its
        /// `GraphqlRootFieldNames` declaration omits.
        pub fn try_schema_builder(
            database: ::graphql_orm::db::Database<#backend_marker>,
        ) -> ::std::result::Result<
            __GomSchemaBuilder,
            ::graphql_orm::graphql::orm::KeysetReadPolicyError,
        > {
            try_schema_builder_with_limits(
                database,
                ::graphql_orm::graphql::orm::SchemaLimits::default(),
            )
        }

        /// Build the schema with limits.
        ///
        /// # Errors
        ///
        /// Returns an error for a repeated entity identity or a Keyset read-policy contradiction.
        ///
        /// # Panics
        ///
        /// Panics when a handwritten root exposes a field its
        /// `GraphqlRootFieldNames` declaration omits.
        pub fn try_schema_builder_with_limits(
            database: ::graphql_orm::db::Database<#backend_marker>,
            limits: ::graphql_orm::graphql::orm::SchemaLimits,
        ) -> ::std::result::Result<
            __GomSchemaBuilder,
            ::graphql_orm::graphql::orm::KeysetReadPolicyError,
        > {
            let operation_catalog = __graphql_orm_try_operation_catalog().map_err(|&error| error)?;
            #root_field_declaration_check
            #page_maximum_check
            database.validate_keyset_read_policies(operation_catalog, &graphql_orm_entity_metadata())?;
            let builder = ::graphql_orm::async_graphql::Schema::build(
                QueryRoot::default(),
                ::std::default::Default::default(),
                ::std::default::Default::default(),
            )
            .data(database.clone())
            .data(::graphql_orm::graphql::orm::DeclaredPageMaximum(GRAPHQL_ORM_MAX_PAGE_LIMIT))
            .extension(::graphql_orm::graphql::orm::PageMaximumValidation)
            .extension(::graphql_orm::graphql::errors::UncodedCallbackMessages(
                database.exposes_uncoded_callback_messages(),
            ))
            .extension(::graphql_orm::graphql::input_validation::GeneratedInputValidation)
            .extension(::graphql_orm::graphql::subscriptions::GeneratedSubscriptionAdmission(
                ::std::iter::IntoIterator::into_iter(
                    &[#(#exposed_subscription_entities::__GOM_SUBSCRIPTION_ROOT_FIELDS),*] as &[&[&str]],
                ).flat_map(|fields| fields.iter().copied()).collect()
            ));
            let builder = limits.apply(builder);
            #federation_enable
            #schema_auth_data
            #(#schema_loader_data)*
            ::core::result::Result::Ok(builder)
        }

        pub fn graphql_orm_entity_metadata(
        ) -> ::std::vec::Vec<&'static ::graphql_orm::graphql::orm::EntityMetadata> {
            vec![
                #(#entity_metadata_items),*
            ]
        }

        pub fn graphql_orm_backup_entities(
        ) -> ::std::vec::Vec<::graphql_orm::graphql::orm::EntityBackupDescriptor> {
            ::graphql_orm::graphql::orm::backup_descriptors_from_entities(
                &graphql_orm_entity_metadata(),
            )
        }

        pub fn graphql_orm_schema_snapshot(
            migration_version: impl Into<String>,
        ) -> ::graphql_orm::graphql::orm::GraphqlOrmSchemaSnapshot {
            ::graphql_orm::graphql::orm::schema_snapshot_from_entities(
                #backend_dialect,
                migration_version,
                &graphql_orm_entity_metadata(),
            )
        }

        pub fn graphql_orm_schema_target(
        ) -> ::graphql_orm::graphql::orm::SchemaTarget {
            ::graphql_orm::graphql::orm::SchemaTarget::from_entities(
                &graphql_orm_entity_metadata(),
                &[
                    #(#entity_rls_items),*
                ],
            )
        }
    }
    .into()
}

fn async_graphql_merged_object_derive() -> proc_macro2::TokenStream {
    quote! { ::graphql_orm::async_graphql::MergedObject }
}

fn emit_chunked_merged(
    name: &str,
    custom_ops: Option<&[proc_macro2::TokenStream]>,
    types: &[proc_macro2::TokenStream],
    derive_macro: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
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
fn select_schema_root(
    name: &str,
    empty: proc_macro2::TokenStream,
    sources: &[proc_macro2::TokenStream],
    opt_outs: &[proc_macro2::TokenStream],
    has_custom_ops: bool,
) -> (proc_macro2::TokenStream, proc_macro2::TokenStream) {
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

struct SchemaRootsArgs {
    backend: Option<syn::LitStr>,
    /// Force `enable_federation()` for a subgraph with no resolvable key.
    federation: bool,
    schema_policy: Option<String>,
    auth: Option<String>,
    /// Require an explicit policy decision on every listed entity.
    require_policies: bool,
    /// Declared maximum page limit of the `Database` this schema serves.
    max_page_limit: Option<u32>,
    /// Emit `graphql_orm_client_metadata()` (#340, #670, #672).
    client_metadata: bool,
    generated_mutations: GeneratedRootExposure,
    generated_subscriptions: GeneratedRootExposure,
    query_custom_ops: Vec<Ident>,
    entities: Vec<Ident>,
    extra_mutation_types: Vec<Ident>,
    extra_query_types: Vec<Ident>,
    extra_subscription_types: Vec<Ident>,
    described_query_types: Vec<Ident>,
    described_mutation_types: Vec<Ident>,
    described_subscription_types: Vec<Ident>,
    semantic_custom_operations: Vec<Ident>,
    semantic_types: Vec<Ident>,
    generated_mutation_allowlist: Vec<Ident>,
    generated_mutation_denylist: Vec<Ident>,
    generated_subscription_allowlist: Vec<Ident>,
    generated_subscription_denylist: Vec<Ident>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GeneratedRootExposure {
    All,
    None,
    Allowlist,
    Denylist,
}

impl GeneratedRootExposure {
    fn parse(label: &str, lit: syn::LitStr) -> syn::Result<Self> {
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

impl Parse for SchemaRootsArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        fn parse_list(content: ParseStream) -> syn::Result<Vec<Ident>> {
            let list = Punctuated::<Ident, Token![,]>::parse_terminated(content)?;
            Ok(list.into_iter().collect())
        }

        fn reject_duplicate<T>(value: &Option<T>, label: &Ident) -> syn::Result<()> {
            if value.is_some() {
                return Err(syn::Error::new(
                    label.span(),
                    format!("duplicate `{}`", label),
                ));
            }
            Ok(())
        }

        let mut backend = None;
        let mut federation = None;
        let mut schema_policy = None;
        let mut auth = None;
        let mut require_policies = None;
        let mut max_page_limit = None;
        let mut client_metadata = None;
        let mut generated_mutations = None;
        let mut generated_subscriptions = None;
        let mut query_custom_ops = None;
        let mut entities = None;
        let mut extra_mutation_types = None;
        let mut extra_query_types = None;
        let mut extra_subscription_types = None;
        let mut described_query_types = None;
        let mut described_mutation_types = None;
        let mut described_subscription_types = None;
        let mut semantic_custom_operations = None;
        let mut semantic_types = None;
        let mut generated_mutation_allowlist = None;
        let mut generated_mutation_allowlist_span = None;
        let mut generated_mutation_denylist = None;
        let mut generated_mutation_denylist_span = None;
        let mut generated_subscription_allowlist = None;
        let mut generated_subscription_allowlist_span = None;
        let mut generated_subscription_denylist = None;
        let mut generated_subscription_denylist_span = None;

        while !input.is_empty() {
            let label: Ident = input.parse()?;
            input.parse::<Token![:]>()?;
            if label == "backend" {
                reject_duplicate(&backend, &label)?;
                backend = Some(input.parse()?);
            } else if label == "federation" {
                reject_duplicate(&federation, &label)?;
                let lit: syn::LitBool = input.parse()?;
                federation = Some(lit.value);
            } else if label == "schema_policy" {
                reject_duplicate(&schema_policy, &label)?;
                let lit: syn::LitStr = input.parse()?;
                let value = lit.value();
                validate_schema_policy(&value, lit.span())?;
                schema_policy = Some(value);
            } else if label == "auth" {
                reject_duplicate(&auth, &label)?;
                let lit: syn::LitStr = input.parse()?;
                let value = lit.value();
                validate_resolver_auth_mode(&value, lit.span())?;
                auth = Some(value);
            } else if label == "require_policies" {
                reject_duplicate(&require_policies, &label)?;
                let lit: syn::LitBool = input.parse()?;
                require_policies = Some(lit.value);
            } else if label == "client_metadata" {
                reject_duplicate(&client_metadata, &label)?;
                let lit: syn::LitBool = input.parse()?;
                client_metadata = Some(lit.value);
            } else if label == "max_page_limit" {
                reject_duplicate(&max_page_limit, &label)?;
                let lit: syn::LitInt = input.parse()?;
                let maximum = lit.base10_parse::<u32>()?;
                if maximum == 0 || i32::try_from(maximum).is_err() {
                    return Err(syn::Error::new(
                        lit.span(),
                        "`max_page_limit` must be a positive integer that fits a GraphQL Int",
                    ));
                }
                max_page_limit = Some(maximum);
            } else if label == "generated_mutations" {
                reject_duplicate(&generated_mutations, &label)?;
                let lit: syn::LitStr = input.parse()?;
                generated_mutations = Some((
                    GeneratedRootExposure::parse("generated_mutations", lit)?,
                    label.span(),
                ));
            } else if label == "generated_subscriptions" {
                reject_duplicate(&generated_subscriptions, &label)?;
                let lit: syn::LitStr = input.parse()?;
                generated_subscriptions = Some((
                    GeneratedRootExposure::parse("generated_subscriptions", lit)?,
                    label.span(),
                ));
            } else if label == "query_custom_ops" {
                reject_duplicate(&query_custom_ops, &label)?;
                let content;
                syn::bracketed!(content in input);
                query_custom_ops = Some(parse_list(&content)?);
            } else if label == "entities" {
                reject_duplicate(&entities, &label)?;
                let content;
                syn::bracketed!(content in input);
                entities = Some(parse_list(&content)?);
            } else if label == "extra_mutation_types" {
                reject_duplicate(&extra_mutation_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                extra_mutation_types = Some(parse_list(&content)?);
            } else if label == "extra_query_types" {
                reject_duplicate(&extra_query_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                extra_query_types = Some(parse_list(&content)?);
            } else if label == "extra_subscription_types" {
                reject_duplicate(&extra_subscription_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                extra_subscription_types = Some(parse_list(&content)?);
            } else if label == "described_query_types" {
                reject_duplicate(&described_query_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                described_query_types = Some(parse_list(&content)?);
            } else if label == "described_mutation_types" {
                reject_duplicate(&described_mutation_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                described_mutation_types = Some(parse_list(&content)?);
            } else if label == "described_subscription_types" {
                reject_duplicate(&described_subscription_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                described_subscription_types = Some(parse_list(&content)?);
            } else if label == "semantic_custom_operations" {
                reject_duplicate(&semantic_custom_operations, &label)?;
                let content;
                syn::bracketed!(content in input);
                semantic_custom_operations = Some(parse_list(&content)?);
            } else if label == "semantic_types" {
                reject_duplicate(&semantic_types, &label)?;
                let content;
                syn::bracketed!(content in input);
                semantic_types = Some(parse_list(&content)?);
            } else if label == "generated_mutation_allowlist" {
                reject_duplicate(&generated_mutation_allowlist, &label)?;
                let content;
                syn::bracketed!(content in input);
                generated_mutation_allowlist = Some(parse_list(&content)?);
                generated_mutation_allowlist_span = Some(label.span());
            } else if label == "generated_mutation_denylist" {
                reject_duplicate(&generated_mutation_denylist, &label)?;
                let content;
                syn::bracketed!(content in input);
                generated_mutation_denylist = Some(parse_list(&content)?);
                generated_mutation_denylist_span = Some(label.span());
            } else if label == "generated_subscription_allowlist" {
                reject_duplicate(&generated_subscription_allowlist, &label)?;
                let content;
                syn::bracketed!(content in input);
                generated_subscription_allowlist = Some(parse_list(&content)?);
                generated_subscription_allowlist_span = Some(label.span());
            } else if label == "generated_subscription_denylist" {
                reject_duplicate(&generated_subscription_denylist, &label)?;
                let content;
                syn::bracketed!(content in input);
                generated_subscription_denylist = Some(parse_list(&content)?);
                generated_subscription_denylist_span = Some(label.span());
            } else {
                return Err(syn::Error::new(
                    label.span(),
                    "expected one of `backend`, `schema_policy`, `auth`, `require_policies`, `max_page_limit`, `client_metadata`, `federation`, `generated_mutations`, `generated_subscriptions`, `query_custom_ops`, `entities`, `extra_query_types`, `extra_mutation_types`, `extra_subscription_types`, `described_query_types`, `described_mutation_types`, `described_subscription_types`, `semantic_custom_operations`, `semantic_types`, `generated_mutation_allowlist`, `generated_mutation_denylist`, `generated_subscription_allowlist`, or `generated_subscription_denylist`",
                ));
            }

            if input.is_empty() {
                break;
            }
            input.parse::<Token![,]>()?;
        }

        let entities = entities.ok_or_else(|| {
            syn::Error::new(proc_macro2::Span::mixed_site(), "expected `entities`")
        })?;
        let query_custom_ops = query_custom_ops.unwrap_or_default();
        let extra_mutation_types = extra_mutation_types.unwrap_or_default();
        let extra_query_types = extra_query_types.unwrap_or_default();
        let extra_subscription_types = extra_subscription_types.unwrap_or_default();
        let described_query_types = described_query_types.unwrap_or_default();
        let described_mutation_types = described_mutation_types.unwrap_or_default();
        let described_subscription_types = described_subscription_types.unwrap_or_default();
        let semantic_custom_operations = semantic_custom_operations.unwrap_or_default();
        let semantic_types = semantic_types.unwrap_or_default();
        let (generated_mutations, generated_mutations_span) = generated_mutations
            .unwrap_or((GeneratedRootExposure::All, proc_macro2::Span::mixed_site()));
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

        let (generated_subscriptions, generated_subscriptions_span) = generated_subscriptions
            .unwrap_or((GeneratedRootExposure::All, proc_macro2::Span::mixed_site()));
        let subscription_allowlist_present = generated_subscription_allowlist.is_some();
        let subscription_denylist_present = generated_subscription_denylist.is_some();
        let generated_subscription_allowlist = generated_subscription_allowlist.unwrap_or_default();
        let generated_subscription_denylist = generated_subscription_denylist.unwrap_or_default();

        if generated_subscriptions != GeneratedRootExposure::Allowlist
            && subscription_allowlist_present
        {
            return Err(syn::Error::new(
                generated_subscription_allowlist_span.unwrap_or(generated_subscriptions_span),
                "`generated_subscription_allowlist` requires `generated_subscriptions: \"allowlist\"`",
            ));
        }
        if generated_subscriptions != GeneratedRootExposure::Denylist
            && subscription_denylist_present
        {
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

        let entity_names: std::collections::BTreeSet<String> =
            entities.iter().map(ToString::to_string).collect();
        for entity in &generated_mutation_allowlist {
            if !entity_names.contains(&entity.to_string()) {
                return Err(syn::Error::new(
                    entity.span(),
                    "`generated_mutation_allowlist` entries must also be listed in `entities`",
                ));
            }
        }
        for entity in &generated_mutation_denylist {
            if !entity_names.contains(&entity.to_string()) {
                return Err(syn::Error::new(
                    entity.span(),
                    "`generated_mutation_denylist` entries must also be listed in `entities`",
                ));
            }
        }
        let mut seen_subscription_allowlist = std::collections::BTreeSet::new();
        for entity in &generated_subscription_allowlist {
            if !seen_subscription_allowlist.insert(entity.to_string()) {
                return Err(syn::Error::new(
                    entity.span(),
                    "duplicate `generated_subscription_allowlist` entry",
                ));
            }
            if !entity_names.contains(&entity.to_string()) {
                return Err(syn::Error::new(
                    entity.span(),
                    "`generated_subscription_allowlist` entries must also be listed in `entities`",
                ));
            }
        }
        let mut seen_subscription_denylist = std::collections::BTreeSet::new();
        for entity in &generated_subscription_denylist {
            if !seen_subscription_denylist.insert(entity.to_string()) {
                return Err(syn::Error::new(
                    entity.span(),
                    "duplicate `generated_subscription_denylist` entry",
                ));
            }
            if !entity_names.contains(&entity.to_string()) {
                return Err(syn::Error::new(
                    entity.span(),
                    "`generated_subscription_denylist` entries must also be listed in `entities`",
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
            .collect::<std::collections::BTreeSet<_>>();
        let described_types = described_query_types
            .iter()
            .chain(&described_mutation_types)
            .chain(&described_subscription_types)
            .map(ToString::to_string)
            .collect::<std::collections::BTreeSet<_>>();
        let legacy_extra_types = extra_query_types
            .iter()
            .chain(&extra_mutation_types)
            .chain(&extra_subscription_types)
            .map(ToString::to_string)
            .collect::<std::collections::BTreeSet<_>>();
        if described_types.len()
            != described_query_types.len()
                + described_mutation_types.len()
                + described_subscription_types.len()
        {
            return Err(syn::Error::new(
                proc_macro2::Span::mixed_site(),
                "a described custom root type may be composed exactly once",
            ));
        }
        if described_types
            .iter()
            .any(|described| legacy_extra_types.contains(described))
        {
            return Err(syn::Error::new(
                proc_macro2::Span::mixed_site(),
                "described custom roots must not be repeated in an extra root list",
            ));
        }
        let mut declared_semantic_roots = std::collections::BTreeSet::new();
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

        Ok(SchemaRootsArgs {
            backend,
            federation: federation.unwrap_or(false),
            schema_policy,
            auth,
            require_policies: require_policies.unwrap_or(false),
            max_page_limit,
            client_metadata: client_metadata.unwrap_or(false),
            generated_mutations,
            generated_subscriptions,
            query_custom_ops,
            entities,
            extra_mutation_types,
            extra_query_types,
            extra_subscription_types,
            described_query_types,
            described_mutation_types,
            described_subscription_types,
            semantic_custom_operations,
            semantic_types,
            generated_mutation_allowlist,
            generated_mutation_denylist,
            generated_subscription_allowlist,
            generated_subscription_denylist,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emit_chunked_merged_keeps_single_custom_ops_chunk_up_to_twelve() {
        let custom_ops: Vec<_> = (0..12)
            .map(|i| {
                let ident = quote::format_ident!("CustomQ{i}");
                quote! { #ident }
            })
            .collect();
        let entities = vec![quote! { ItemQueries }];
        let tokens = emit_chunked_merged(
            "Query",
            Some(&custom_ops),
            &entities,
            async_graphql_merged_object_derive(),
        );
        let rendered = tokens.to_string();
        assert!(rendered.contains("pub struct QueryRootCustomOpsChunk ("));
        assert!(!rendered.contains("QueryRootCustomOpsChunk0"));
        assert!(rendered.contains("pub struct QueryRootChunk0 ("));
        assert!(!rendered.contains("QueryRootGroup0_0"));
    }

    #[test]
    fn emit_chunked_merged_chunks_large_custom_ops_and_groups_deep_roots() {
        let custom_ops: Vec<_> = (0..28)
            .map(|i| {
                let ident = quote::format_ident!("CustomQ{i}");
                quote! { #ident }
            })
            .collect();
        let entities: Vec<_> = (0..150)
            .map(|i| {
                let ident = quote::format_ident!("Entity{i}Queries");
                quote! { #ident }
            })
            .collect();
        let tokens = emit_chunked_merged(
            "Query",
            Some(&custom_ops),
            &entities,
            async_graphql_merged_object_derive(),
        );
        let file: syn::File = syn::parse2(tokens).expect("valid Rust file");
        let structs: Vec<_> = file
            .items
            .iter()
            .filter_map(|item| match item {
                syn::Item::Struct(item_struct) => Some(item_struct),
                _ => None,
            })
            .collect();
        // No generated MergedObject tuple struct ever exceeds 12 fields.
        for item_struct in &structs {
            assert!(
                item_struct.fields.len() <= 12,
                "{} has {} fields (> 12)",
                item_struct.ident,
                item_struct.fields.len()
            );
        }
        let names: Vec<String> = structs.iter().map(|s| s.ident.to_string()).collect();
        assert!(names.contains(&"QueryRootCustomOpsChunk0".to_string()));
        assert!(names.contains(&"QueryRootCustomOpsChunk1".to_string()));
        assert!(names.contains(&"QueryRootCustomOpsChunk2".to_string()));
        assert!(names.contains(&"QueryRootChunk0".to_string()));
        assert!(names.contains(&"QueryRootChunk12".to_string()));
        assert!(names.contains(&"QueryRootGroup0_0".to_string()));
        assert!(names.contains(&"QueryRootGroup0_1".to_string()));
        assert!(names.contains(&"QueryRoot".to_string()));
    }
}
