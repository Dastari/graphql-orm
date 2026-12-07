use super::codegen::{EntityCodegenAccum, EntityCodegenContext, generate_complex_identity_fields};
use super::codegen_traits::emit_full_entity_traits;
use super::entity_attrs::{bounded_generated_identifier, has_repository_entity_attribute};
use super::helpers::{
    DefaultSort, implicit_id_db_column, order_field_variant, primary_key_default_sort,
    render_default_sort,
};
use super::metadata::ParsedField;
use super::policy_rls::schema_policy_tokens;
use super::projections::generate_projection_definitions;
use super::sql_types::is_byte_vec_type;
use crate::backend::{BackendKind, backend_quote_identifier_path, backend_render_identifier_path};
use proc_macro2::TokenStream;
use quote::quote;

pub(super) struct EntityEmitParts {
    pub(super) default_sort: String,
    pub(super) default_sort_terms: Vec<TokenStream>,
    pub(super) has_spatial_fields: bool,
    pub(super) primary_key: String,
    pub(super) primary_key_literals: Vec<syn::LitStr>,
    pub(super) schema_policy_const: TokenStream,
    pub(super) search_schema_impl: TokenStream,
    pub(super) searchable_entity_impl: TokenStream,
    pub(super) where_input_name: syn::Ident,
    pub(super) order_by_name: syn::Ident,
    pub(super) where_input_name_str: String,
    pub(super) order_by_name_str: String,
    pub(super) struct_name_str: String,
    pub(super) is_repository_entity: bool,
    pub(super) aggregate_field_definition: TokenStream,
    pub(super) projection_definitions: TokenStream,
    pub(super) order_field_definition: TokenStream,
    pub(super) order_by_match_arms: Vec<TokenStream>,
    pub(super) semantic_lifetime_value: TokenStream,
    pub(super) managed_version_field_tokens: TokenStream,
    pub(super) identity_field_error: Option<TokenStream>,
    pub(super) object_impl: TokenStream,
    pub(super) semantic_fields: TokenStream,
    pub(super) computed_object_fields_impl: TokenStream,
    pub(super) persisted_field_names_impl: TokenStream,
    pub(super) parameter_types_impl: Option<TokenStream>,
    pub(super) sensitive_json_keys_impl: Option<TokenStream>,
}

pub(super) fn emit_entity_tokens(
    ctx: &EntityCodegenContext<'_>,
    parsed_fields: &[ParsedField],
    mut accum: EntityCodegenAccum,
    identity_names: Option<&mut Vec<&'static str>>,
) -> syn::Result<TokenStream> {
    let input = ctx.input;
    let identity_only = ctx.identity_only;
    let struct_name = ctx.struct_name;
    let fields = ctx.fields;
    let entity_meta = &ctx.entity_meta;
    let backend = ctx.backend;
    let backend_marker = &ctx.backend_marker;
    let row_type = &ctx.row_type;
    let helper_import = &ctx.helper_import;
    let entity_name_lit = &ctx.entity_name_lit;
    let schema_only = ctx.schema_only;
    let schema_only_override = ctx.schema_only_override;
    let backup_enabled = ctx.backup_enabled;
    let append_only = ctx.append_only;
    let retention_policy = &ctx.retention_policy;
    let backup_export_order = &ctx.backup_export_order;
    let backup_restore_order = &ctx.backup_restore_order;
    let graphql_rename_fields = ctx.entity_meta.graphql_rename_fields.as_deref();
    let serde_rename_all = ctx.entity_meta.serde_rename_all.as_deref();
    let entity_description = &ctx.entity_description;
    let entity_classification_tokens = &ctx.entity_classification_tokens;
    let field_case_rule = ctx.field_case_rule;
    let read_policy = &ctx.read_policy;
    let write_policy = &ctx.write_policy;
    let policy_decision_declared = ctx.policy_decision_declared;
    let legacy_graphql_complex = ctx.legacy_graphql_complex;
    let externally_owned_object = ctx.externally_owned_object;
    let hosts_object_fields = ctx.hosts_object_fields;
    let raw_table_name = ctx.raw_table_name.as_str();
    let table_name = &ctx.table_name;
    let rls_impl = &ctx.rls_impl;
    let plural_name = &ctx.plural_name;
    let composite_unique_indexes = &ctx.composite_unique_indexes;
    let plain_object = ctx.plain_object;
    let hidden_input_member_defs = &ctx.hidden_input_member_defs;
    let relation_readability_impl = &ctx.relation_readability_impl;
    let aggregate_field_name = &ctx.aggregate_field_name;
    let guarded_update_schema_method = &ctx.guarded_update_schema_method;
    let policy_object_witness = &ctx.policy_object_witness;
    let mssql_resolved_type_checks = &ctx.mssql_resolved_type_checks;

    let EntityCodegenAccum {
        ref mut object_field_names,
        ref declared_field_names,
        ref index_defs,
        ref column_names,
        ref search_column_names,
        ref search_base_columns,
        ref projected_column_names,
        ref mssql_parameter_types,
        ref column_defs,
        ref constraint_defs,
        ref mut primary_key_cols,
        ref mut primary_key_declarations,
        ref persisted_columns,
        ref relation_metadata_defs,
        ref search_field_defs,
        ref search_json_path_defs,
        ref search_relation_defs,
        ref search_document_chunks,
        ref sortable_columns,
        ref search_relation_policy_tokens,
        ref mut object_field_methods,
        ref mut scalar_object_fields,
        ref mut identity_field_methods,
        ref mut identity_field_names,
        ref managed_version_api_name,
        ref repository_field_policy_defs,
        ref sensitive_json_keys,
        ref persisted_field_rust_names,
        ref search_document_field_names,
        ref search_relation_field_checks,
        ref search_relation_traversal_checks,
        ref search_relation_hit_checks,
        ref mut subscription_field_policy_arms,
        ref semantic_field_defs,
        ref mut semantic_lifetime,
        ref aggregate_field_variants,
        ref aggregate_field_match_arms,
        ref mut derived_order_field_variants,
        ref mut derived_order_field_arms,
        ref relation_target_checks,
        ..
    } = accum;
    let semantic_lifetime = semantic_lifetime.take();
    let derived_order_field_variants = std::mem::take(derived_order_field_variants);
    let derived_order_field_arms = std::mem::take(derived_order_field_arms);

    if primary_key_cols.is_empty() {
        // Without `#[primary_key]`, an `id` field is the key; use its physical
        // column so a `db_column` rename reaches every key consumer.
        let implicit_key = implicit_id_db_column(parsed_fields).unwrap_or_else(|| "id".to_string());
        primary_key_cols.push(backend_quote_identifier_path(backend, &implicit_key));
        primary_key_declarations.push(implicit_key);
    }
    // An omitted default sort orders by every primary-key column, in
    // declaration order. A key that is not named `id` must not fall back to a
    // literal `id` column (#404).
    let DefaultSort {
        sql: default_sort,
        terms,
    } = match &entity_meta.default_sort {
        Some(literal) => render_default_sort(backend, raw_table_name, literal, persisted_columns)?,
        None => DefaultSort {
            sql: primary_key_default_sort(backend, primary_key_cols),
            terms: primary_key_declarations
                .iter()
                .zip(primary_key_cols.iter())
                .map(|(column, key)| {
                    (
                        column.clone(),
                        backend_render_identifier_path(backend, key),
                        false,
                    )
                })
                .collect(),
        },
    };
    let default_sort_terms = terms
        .iter()
        .map(|(column, expression, descending)| {
            quote! {
                ::graphql_orm::graphql::orm::DefaultSortTerm {
                    column: #column,
                    expression: #expression,
                    descending: #descending,
                }
            }
        })
        .collect::<Vec<_>>();
    let has_spatial_fields = parsed_fields.iter().any(|parsed| {
        !parsed.meta.is_relation && !parsed.meta.skip_db && parsed.meta.spatial.is_some()
    });
    let primary_key = primary_key_cols.first().map(String::as_str).unwrap_or("id");
    let primary_key_literals: Vec<syn::LitStr> = primary_key_cols
        .iter()
        .map(|column| syn::LitStr::new(column, struct_name.span()))
        .collect();
    let schema_policy_const = schema_policy_tokens(entity_meta.schema_policy.as_deref());
    let columns_array: Vec<&str> = column_names.iter().map(|s| s.as_str()).collect();
    let has_search = !search_field_defs.is_empty()
        || !search_json_path_defs.is_empty()
        || !search_relation_defs.is_empty();
    let search_config = entity_meta.search.clone().unwrap_or_default();
    let search_enabled = search_config.index;
    let search_language = search_config.language;
    let search_tokenizer = search_config.tokenizer;
    let search_min_token_len = search_config.min_token_len;
    let search_fallback_enabled = search_config.fallback_enabled;
    let search_index_name = bounded_generated_identifier(format!(
        "idx_gom_search_{}_vector",
        raw_table_name.replace('.', "_")
    ));
    let search_pk = parsed_fields
        .iter()
        .find(|parsed| {
            parsed.meta.is_primary_key && !parsed.meta.is_relation && !parsed.meta.skip_db
        })
        .or_else(|| {
            parsed_fields.iter().find(|parsed| {
                parsed
                    .field
                    .ident
                    .as_ref()
                    .is_some_and(|ident| ident == "id")
                    && !parsed.meta.is_relation
                    && !parsed.meta.skip_db
            })
        });
    let search_pk_field = search_pk
        .and_then(|parsed| parsed.field.ident.clone())
        .unwrap_or_else(|| syn::Ident::new("id", struct_name.span()));
    let search_pk_is_bytes = search_pk.is_some_and(|parsed| is_byte_vec_type(&parsed.field.ty));
    let search_strategy = match backend {
        BackendKind::Postgres => {
            quote! { ::graphql_orm::graphql::orm::SearchIndexStrategy::PostgresTsvector }
        }
        BackendKind::Sqlite => {
            quote! { ::graphql_orm::graphql::orm::SearchIndexStrategy::SqliteFts5 }
        }
        BackendKind::Mssql => {
            quote! { ::graphql_orm::graphql::orm::SearchIndexStrategy::MssqlFullText }
        }
    };
    let search_schema_impl = if has_search {
        quote! {
            impl ::graphql_orm::graphql::orm::DatabaseSearchSchema for #struct_name {
                fn search_index() -> ::core::option::Option<&'static ::graphql_orm::graphql::orm::SearchIndexDef> {
                    static FIELDS: &[::graphql_orm::graphql::orm::SearchFieldDef] = &[
                        #(#search_field_defs),*
                    ];
                    static JSON_PATHS: &[::graphql_orm::graphql::orm::SearchJsonPathDef] = &[
                        #(#search_json_path_defs),*
                    ];
                    static RELATIONS: &[::graphql_orm::graphql::orm::SearchRelationFieldDef] = &[
                        #(#search_relation_defs),*
                    ];
                    static INDEX: ::graphql_orm::graphql::orm::SearchIndexDef =
                        ::graphql_orm::graphql::orm::SearchIndexDef {
                            entity_name: #entity_name_lit,
                            table_name: #table_name,
                            primary_key: #primary_key,
                            index_name: #search_index_name,
                            strategy: #search_strategy,
                            enabled: #search_enabled,
                            language: #search_language,
                            tokenizer: #search_tokenizer,
                            min_token_len: #search_min_token_len,
                            fallback_enabled: #search_fallback_enabled,
                            fields: FIELDS,
                            json_paths: JSON_PATHS,
                            relations: RELATIONS,
                        };
                    ::core::option::Option::Some(&INDEX)
                }
            }
        }
    } else {
        quote! {
            impl ::graphql_orm::graphql::orm::DatabaseSearchSchema for #struct_name {}
        }
    };
    let searchable_entity_impl = if has_search {
        let unused_projection_name = |base: &str| {
            let mut name = base.to_owned();
            for suffix in 1..=projected_column_names.len() {
                if !projected_column_names.contains(&name) {
                    break;
                }
                name = format!("{base}_{suffix}");
            }
            name
        };
        let key_column = unused_projection_name("__gom_search_pk");
        let score_column = unused_projection_name("__gom_search_score");

        let search_key = if search_pk_is_bytes {
            quote! { ::graphql_orm::graphql::orm::binary_key_id(&self.#search_pk_field) }
        } else {
            quote! { self.#search_pk_field.to_string() }
        };
        let search_key_json_fallback = search_key.clone();
        let search_relation_hit_method = if !search_relation_hit_checks.is_empty() {
            quote! {
                fn authorize_search_relation_hits<'a, B: ::graphql_orm::graphql::orm::OrmBackend>(
                    hits: &'a [&'a Self],
                    db: &'a ::graphql_orm::db::Database<B>,
                    ctx: ::core::option::Option<&'a ::graphql_orm::async_graphql::Context<'_>>,
                    auth: ::core::option::Option<&'a ::graphql_orm::graphql::orm::DbAuthContext>,
                ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::async_graphql::Result<::std::vec::Vec<bool>>>
                where
                    Self: ::core::marker::Sized + ::core::marker::Send + ::core::marker::Sync,
                {
                    ::std::boxed::Box::pin(async move {
                        let ::core::option::Option::Some(typed_db) =
                            (db as &dyn ::core::any::Any)
                                .downcast_ref::<::graphql_orm::db::Database<#backend_marker>>()
                        else {
                            return ::core::result::Result::Err(
                                ::graphql_orm::graphql::errors::OrmPublicError::new(
                                    ::graphql_orm::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                                )
                                .with_internal("search_relation hit authorization backend mismatch")
                                .into_graphql_error(),
                            );
                        };
                        let mut __gom_allowed_hits = ::std::vec![true; hits.len()];
                        #(#search_relation_hit_checks)*
                        ::core::result::Result::Ok(__gom_allowed_hits)
                    })
                }
            }
        } else {
            quote! {}
        };
        quote! {
            impl ::graphql_orm::graphql::orm::SearchableEntity for #struct_name {
                const SEARCH_KEY_IS_BINARY: bool = #search_pk_is_bytes;
                const POSTGRES_SEARCH_BASE_COLUMNS: &'static [&'static str] = &[#(#search_base_columns),*];
                const SEARCH_KEY_COLUMN: &'static str = #key_column;
                const SEARCH_SCORE_COLUMN: &'static str = #score_column;

                fn search_projection() -> &'static [&'static str] {
                    &[#(#search_column_names),*]
                }

                fn search_key(&self) -> String {
                    #search_key
                }

                fn search_key_json(&self) -> ::graphql_orm::serde_json::Value {
                    ::graphql_orm::serde_json::to_value(&self.#search_pk_field)
                        .unwrap_or_else(|_| ::graphql_orm::serde_json::Value::String(#search_key_json_fallback))
                }

                fn search_document(&self) -> ::graphql_orm::graphql::orm::SearchDocument {
                    let mut chunks = ::std::vec::Vec::new();
                    #(#search_document_chunks)*
                    ::graphql_orm::graphql::orm::SearchDocument {
                        entity_pk: self.search_key(),
                        entity_pk_json: self.search_key_json(),
                        chunks,
                    }
                }

                fn authorize_search_relation_targets(
                    ctx: &::graphql_orm::async_graphql::Context<'_>,
                ) -> ::graphql_orm::async_graphql::Result<()> {
                    let _ = ctx;
                    #(#search_relation_traversal_checks)*
                    ::core::result::Result::Ok(())
                }

                fn search_relation_source_policies(
                ) -> ::core::option::Option<::std::vec::Vec<::graphql_orm::graphql::orm::SearchSourcePolicy>> {
                    #[allow(unused_mut)]
                    let mut sources = ::std::vec::Vec::new();
                    #(#search_relation_policy_tokens)*
                    ::core::option::Option::Some(sources)
                }

                #search_relation_hit_method
            }
        }
    } else {
        quote! {}
    };

    // Generate type names (as strings for #[graphql(name = "...")] and as idents for struct names)
    let where_input_name = quote::format_ident!("{}WhereInput", struct_name);
    let order_by_name = quote::format_ident!("{}OrderByInput", struct_name);
    let where_input_name_str = where_input_name.to_string();
    let order_by_name_str = order_by_name.to_string();
    let struct_name_str = struct_name.to_string();
    if entity_meta.aggregate && aggregate_field_variants.is_empty() {
        return Err(syn::Error::new(
            struct_name.span(),
            "aggregate = true requires at least one public persisted readable field",
        ));
    }
    let aggregate_field_name_str = aggregate_field_name.to_string();
    let is_repository_entity = has_repository_entity_attribute(&input.attrs);
    let aggregate_field_definition = if aggregate_field_variants.is_empty() {
        quote! {}
    } else {
        let aggregate_enum_def = if is_repository_entity {
            quote! {
                /// Closed public fields accepted by typed aggregate queries for this entity.
                #[derive(
                    Clone,
                    Copy,
                    Debug,
                    Eq,
                    Hash,
                    PartialEq,
                )]
                #[allow(clippy::enum_variant_names)]
                pub enum #aggregate_field_name {
                    #(#aggregate_field_variants),*
                }
            }
        } else {
            crate::input_object::graphql_enum(quote! {
                /// Closed public fields accepted by typed aggregate queries for this entity.
                #[derive(
                    Clone,
                    Copy,
                    Debug,
                    Eq,
                    Hash,
                    PartialEq,
                )]
                #[graphql(name = #aggregate_field_name_str, rename_items = #field_case_rule)]
                #[allow(clippy::enum_variant_names)]
                pub enum #aggregate_field_name {
                    #(#aggregate_field_variants),*
                }
            })
        };
        quote! {
        #aggregate_enum_def

        impl ::graphql_orm::graphql::orm::TypedAggregateField<#struct_name>
            for #aggregate_field_name
        {
            fn entity_type_id() -> ::core::option::Option<::std::any::TypeId> {
                ::core::option::Option::Some(::std::any::TypeId::of::<#struct_name>())
            }
            fn aggregate_field(self) -> &'static ::graphql_orm::graphql::orm::AggregateFieldRef {
                match self {
                    #(#aggregate_field_match_arms),*
                }
            }
        }

        impl #struct_name {
            /// Begins a policy-aware typed grouped aggregate query.
            pub fn aggregate<'a>(
                db: &'a ::graphql_orm::db::Database<#backend_marker>,
            ) -> ::graphql_orm::graphql::orm::GroupedAggregateQuery<
                'a,
                Self,
                #where_input_name,
                #aggregate_field_name,
                #backend_marker,
            > {
                ::graphql_orm::graphql::orm::GroupedAggregateQuery::new(db)
            }
        }
        }
    };
    let projection_definitions = generate_projection_definitions(
        backend,
        struct_name,
        entity_meta,
        parsed_fields,
        &where_input_name,
        &order_by_name,
        backend_marker,
        row_type,
        helper_import,
        &input.vis,
    )?;

    // The Rust-only ordered form: one variant per order-input field. It is
    // not a GraphQL type, so the schema is unchanged.
    let order_field_enum = quote::format_ident!("{}OrderField", struct_name);
    let mut order_field_variants: Vec<syn::Ident> = sortable_columns
        .iter()
        .map(|(field_ident, _)| order_field_variant(field_ident))
        .collect();
    order_field_variants.extend(derived_order_field_variants);
    let mut order_field_arms: Vec<_> = sortable_columns
        .iter()
        .zip(&order_field_variants)
        .map(|((field_ident, _), variant)| {
            quote! { Self::#variant => order.#field_ident = ::core::option::Option::Some(direction), }
        })
        .collect();
    order_field_arms.extend(derived_order_field_arms);
    let order_field_definition = if order_field_variants.is_empty() {
        quote! {}
    } else {
        let enum_doc = format!(
            "One orderable field of `{struct_name}`, for ordering with explicit precedence.\n\n\
             `order_by_fields([(Field::A, Asc), (Field::B, Asc)])` on a generated query builder \
             sorts by `A` first, then `B`, whatever order the entity declares its fields in. \
             One `{order_by_name_str}` value with several fields set cannot express that: it \
             always sorts in field declaration order."
        );
        quote! {
            #[doc = #enum_doc]
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
            pub enum #order_field_enum {
                #(#order_field_variants,)*
            }

            impl ::graphql_orm::graphql::orm::DatabaseOrderField for #order_field_enum {
                type OrderBy = #order_by_name;

                fn order(
                    self,
                    direction: ::graphql_orm::graphql::orm::OrderDirection,
                ) -> #order_by_name {
                    let mut order = #order_by_name::default();
                    match self {
                        #(#order_field_arms)*
                    }
                    order
                }
            }
        }
    };

    // Generate order_by to_sql_order implementation
    let order_by_match_arms: Vec<_> = sortable_columns
        .iter()
        .map(|(field_ident, col)| {
            quote! {
                if let ::core::option::Option::Some(dir) = &self.#field_ident {
                    parts.push(format!("{} {}", #col, dir.to_sql()));
                }
            }
        })
        .collect();

    if !schema_only
        && let Ok(primary_key_fields) = crate::operations::collect_primary_key_fields(
            struct_name,
            fields,
            graphql_rename_fields,
            serde_rename_all,
        )
        && let Ok(Some(parts)) = crate::federation::resolve_node_id_parts(
            struct_name,
            entity_meta,
            &primary_key_fields,
            backend,
        )
    {
        let record =
            if identity_only && legacy_graphql_complex && entity_meta.compose_complex_object {
                quote! { self.0 }
            } else {
                quote! { self }
            };
        let method = crate::federation::node_id_field_tokens(
            &struct_name_str,
            &quote! { #entity_name_lit },
            backend_marker,
            &record,
            &parts,
        );
        if plain_object {
            scalar_object_fields.push(crate::federation::node_id_scalar_field(
                &struct_name_str,
                &quote! { #entity_name_lit },
                &parts,
            ));
        }
        object_field_names.push("NodeId".to_owned());
        object_field_methods.push(method.clone());
        identity_field_methods.push(method);
        identity_field_names.push("NodeId");
        subscription_field_policy_arms.push(quote! {
            "NodeId" => ::core::option::Option::Some(("__gom_node_id", true, ::core::option::Option::None)),
        });
    }

    if let Some(names) = identity_names {
        names.extend(identity_field_names.iter().copied());
        return Ok(quote! { #(#identity_field_methods)* });
    }

    let semantic_lifetime_value = match (&entity_meta.lifetime, semantic_lifetime) {
        (_, Some(tokens)) => tokens,
        (Some(lifetime), None) => {
            return Err(syn::Error::new(
                lifetime.span,
                format!(
                    "lifetime field `{}` is not a readable persisted scalar field of this entity",
                    lifetime.field
                ),
            ));
        }
        (None, None) => quote! { ::core::option::Option::None },
    };
    let managed_version_field_tokens = match &managed_version_api_name {
        Some(name) if !schema_only => quote! { ::core::option::Option::Some(#name) },
        _ => quote! { ::core::option::Option::None },
    };
    // Reported beside the expansion so one misnamed field is the only error.
    let identity_field_error = crate::composed_identity::check_struct_fields(
        parsed_fields,
        externally_owned_object,
        graphql_rename_fields,
        serde_rename_all,
        entity_meta.node_id.is_some(),
        managed_version_api_name.is_some(),
    )
    .err()
    .map(|error| error.to_compile_error());
    // `GraphQLSchemaEntity` has no generated object, but a relation-less composed
    // entity still needs its composed object, which `GraphQLRelations` leaves to
    // the entity derive.
    let schema_entity_composed = if schema_only_override
        && !entity_meta.schema_only
        && crate::relations::entity_owns_composed_object(
            legacy_graphql_complex,
            entity_meta,
            parsed_fields,
        ) {
        let (identity_fields, identity_names) = generate_complex_identity_fields(input)?;
        if identity_names.is_empty() {
            quote! {}
        } else {
            let composed =
                crate::relations::composed_object_tokens(input, identity_fields, &identity_names);
            quote! {
                #composed

                impl #struct_name {
                    #[doc(hidden)]
                    pub const __GOM_GENERATED_RELATION_FIELDS: &'static [&'static str] = &[];

                    #[doc(hidden)]
                    pub fn __gom_generated_relation_fields() -> &'static [&'static str] {
                        Self::__GOM_GENERATED_RELATION_FIELDS
                    }
                }
            }
        }
    } else {
        quote! {}
    };
    // A composed object reaches the schema only through `#[graphql_complex_object]`,
    // whichever derive emits it, so a declared key needs that impl too.
    let composed_mounted = if !schema_only
        && legacy_graphql_complex
        && entity_meta.compose_complex_object
        && entity_meta.node_id.is_some()
    {
        quote! {
            const _: () = {
                const fn assert_mounted<
                    T: ::graphql_orm::graphql::orm::GeneratedComplexObjectMounted,
                >() {}
                assert_mounted::<#struct_name>();
            };
        }
    } else {
        quote! {}
    };
    let object_impl = if !schema_only
        && !identity_field_methods.is_empty()
        && crate::relations::entity_owns_composed_object(
            legacy_graphql_complex,
            entity_meta,
            parsed_fields,
        ) {
        // No relation resolvers exist, so mount the identity fields here for
        // `#[graphql_complex_object]` to flatten beside the handwritten ones.
        let (identity_fields, identity_names) = generate_complex_identity_fields(input)?;
        let composed =
            crate::relations::composed_object_tokens(input, identity_fields, &identity_names);
        quote! {
            #composed
            #composed_mounted

            impl #struct_name {
                #[doc(hidden)]
                pub const __GOM_GENERATED_RELATION_FIELDS: &'static [&'static str] = &[];

                #[doc(hidden)]
                pub fn __gom_generated_relation_fields() -> &'static [&'static str] {
                    Self::__GOM_GENERATED_RELATION_FIELDS
                }
            }
        }
    } else if legacy_graphql_complex && entity_meta.node_id.is_some() {
        // The relation derive owns the ComplexObject implementation. Require it
        // rather than accepting a resolvable key whose field was never emitted.
        quote! {
            const _: () = {
                const fn assert_mounted<
                    T: ::graphql_orm::graphql::orm::GeneratedComplexIdentityFields,
                >() {}
                assert_mounted::<#struct_name>();
            };
            #composed_mounted
        }
    } else if schema_only || legacy_graphql_complex {
        quote! {}
    } else if hosts_object_fields {
        crate::object_fields::host_tokens(
            struct_name,
            entity_description,
            entity_name_lit,
            backend_marker,
            graphql_rename_fields,
            serde_rename_all,
            object_field_names,
            declared_field_names,
            object_field_methods,
        )
    } else if !scalar_object_fields.is_empty()
        && scalar_object_fields.len() == object_field_methods.len()
        && object_field_names
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == object_field_names.len()
    {
        crate::scalar_object::expand(
            struct_name,
            entity_description,
            backend_marker,
            scalar_object_fields,
        )
    } else {
        quote! {
            #[doc = #entity_description]
            #[::graphql_orm::async_graphql::Object]
            impl #struct_name {
                #(#object_field_methods)*
            }
        }
    };

    // Not opted in, both stay exactly as they were.
    let (semantic_fields, computed_object_fields_impl) = if hosts_object_fields && !schema_only {
        (
            quote! {
                ::graphql_orm::graphql::orm::__gom_with_computed_fields::<Self>(
                    vec![#(#semantic_field_defs),*],
                    #entity_classification_tokens,
                )
            },
            quote! {
                fn computed_object_fields() -> &'static [::graphql_orm::graphql::orm::ComputedObjectFieldDef] {
                    <Self as ::graphql_orm::graphql::orm::HandwrittenObjectFields>::FIELDS
                }
            },
        )
    } else {
        (quote! { vec![#(#semantic_field_defs),*] }, quote! {})
    };
    let persisted_field_names_impl = quote! {
        impl #struct_name {
            /// Rust names of the entity's persisted fields, for generated
            /// compile-time checks in other derives.
            #[doc(hidden)]
            pub const __GOM_PERSISTED_FIELD_NAMES: &'static [&'static str] =
                &[#(#persisted_field_rust_names),*];
            /// Persisted Rust fields eligible for generated relation search documents.
            #[doc(hidden)]
            pub const __GOM_SEARCH_DOCUMENT_FIELD_NAMES: &'static [&'static str] =
                &[#(#search_document_field_names),*];
        }
    };
    let parameter_types_impl = (!mssql_parameter_types.is_empty()).then(|| {
        quote! {
            const MSSQL_PARAMETER_TYPES: &'static [(&'static str, &'static str)] =
                &[#(#mssql_parameter_types),*];
        }
    });
    let sensitive_json_keys_impl = (!sensitive_json_keys.is_empty()).then(|| {
        let keys = sensitive_json_keys.iter().collect::<Vec<_>>();
        quote! {
            fn __gom_sensitive_json_keys() -> &'static [&'static str] {
                &[#(#keys),*]
            }
        }
    });
    if schema_only {
        return Ok(quote! {
            #(#mssql_resolved_type_checks)*
            #schema_entity_composed
            #identity_field_error
            #relation_readability_impl
            #(#relation_target_checks)*
        #persisted_field_names_impl
        #(#search_relation_field_checks)*
            #rls_impl
            #policy_object_witness
            #search_schema_impl
            #searchable_entity_impl

            impl ::graphql_orm::graphql::orm::DatabaseEntity for #struct_name {
                const TABLE_NAME: &'static str = #table_name;
                const PLURAL_NAME: &'static str = #plural_name;
                const PRIMARY_KEY: &'static str = #primary_key;
                const PRIMARY_KEYS: &'static [&'static str] = &[#(#primary_key_literals),*];
                const SCHEMA_POLICY: ::core::option::Option<::graphql_orm::graphql::orm::SchemaPolicy> = #schema_policy_const;
                const DEFAULT_SORT: &'static str = #default_sort;
                const DEFAULT_SORT_TERMS: &'static [::graphql_orm::graphql::orm::DefaultSortTerm] =
                    &[#(#default_sort_terms),*];
                #parameter_types_impl

                fn column_names() -> &'static [&'static str] {
                    &[#(#columns_array),*]
                }
            }

            impl ::graphql_orm::graphql::orm::DatabaseSchema for #struct_name {
                #guarded_update_schema_method
                fn columns() -> &'static [::graphql_orm::graphql::orm::ColumnDef] {
                    static COLUMNS: &[::graphql_orm::graphql::orm::ColumnDef] = &[
                        #(#column_defs),*
                    ];
                    COLUMNS
                }

                fn indexes() -> &'static [::graphql_orm::graphql::orm::IndexDef] {
                    static INDEXES: &[::graphql_orm::graphql::orm::IndexDef] = &[
                        #(#index_defs),*
                    ];
                    INDEXES
                }

                fn composite_unique_indexes() -> &'static [&'static [&'static str]] {
                    static UNIQUE_INDEXES: &[&[&str]] = &[
                        #(#composite_unique_indexes),*
                    ];
                    UNIQUE_INDEXES
                }

                fn check_constraints() -> &'static [::graphql_orm::graphql::orm::CheckConstraintDef] {
                    static CONSTRAINTS: &[::graphql_orm::graphql::orm::CheckConstraintDef] = &[
                        #(#constraint_defs),*
                    ];
                    CONSTRAINTS
                }
            }

            impl ::graphql_orm::graphql::orm::EntityRelations for #struct_name {
                fn relation_metadata() -> &'static [::graphql_orm::graphql::orm::RelationMetadata] {
                    // Inherent methods win over this local blanket fallback.
                    // No witness means no generated getter ownership.
                    #[allow(dead_code)]
                    trait OutputFallback {
                        fn __gom_exposed_relation_fields() -> &'static [&'static str] { &[] }
                    }
                    impl<T> OutputFallback for T {}
                    static RELATIONS: ::std::sync::OnceLock<::std::boxed::Box<[::graphql_orm::graphql::orm::RelationMetadata]>> =
                        ::std::sync::OnceLock::new();
                    RELATIONS.get_or_init(|| {
                        let _generated_output = #struct_name::__gom_exposed_relation_fields();
                        vec![#(#relation_metadata_defs),*].into_boxed_slice()
                    })
                }
            }

            impl ::graphql_orm::graphql::orm::Entity for #struct_name {
                const POLICY_DECISION_DECLARED: bool = #policy_decision_declared;

                fn entity_name() -> &'static str {
                    #struct_name_str
                }

                fn metadata() -> &'static ::graphql_orm::graphql::orm::EntityMetadata {
                    static METADATA: ::std::sync::OnceLock<::graphql_orm::graphql::orm::EntityMetadata> =
                        ::std::sync::OnceLock::new();
                    METADATA.get_or_init(|| {
                        ::graphql_orm::graphql::orm::EntityMetadata::from_schema_with_retention::<Self>(
                            #struct_name_str,
                            #backup_enabled,
                            #backup_export_order,
                            #backup_restore_order,
                            #read_policy,
                            #write_policy,
                            #append_only,
                            #retention_policy,
                        )
                    })
                }

                fn graphql_semantic_metadata() -> ::core::option::Option<&'static ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata> {
                    static METADATA: ::std::sync::OnceLock<
                        ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata
                    > = ::std::sync::OnceLock::new();
                    ::core::option::Option::Some(METADATA.get_or_init(|| {
                        ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata {
                            generated_input_members: vec![#(#hidden_input_member_defs),*],
                            entity_name: ::std::string::ToString::to_string(#struct_name_str),
                            description: ::std::string::ToString::to_string(#entity_description),
                            default_classification: #entity_classification_tokens,
                            fields: vec![#(#semantic_field_defs),*].into_boxed_slice(),
                            label_fields: ::std::vec::Vec::new(),
                            record_version: ::core::option::Option::None,
                        }
                    }))
                }

                fn subscription_field_policy(field: &str) -> ::core::option::Option<(&'static str, bool, ::core::option::Option<&'static str>)> {
                    match field { #(#subscription_field_policy_arms)* _ => ::core::option::Option::None }
                }

                fn repository_field_policies() -> &'static [::graphql_orm::graphql::orm::RepositoryFieldPolicyDef] {
                    static FIELDS: &[::graphql_orm::graphql::orm::RepositoryFieldPolicyDef] = &[
                        #(#repository_field_policy_defs),*
                    ];
                    FIELDS
                }
                #sensitive_json_keys_impl
            }

            impl ::graphql_orm::graphql::orm::GraphqlSemanticResultTypeMetadata for #struct_name {
                fn graphql_semantic_result_type(
                ) -> &'static ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata {
                    <Self as ::graphql_orm::graphql::orm::Entity>
                        ::graphql_semantic_metadata()
                        .expect("GraphQLEntity must emit semantic metadata")
                }
            }
        });
    }

    let primary_key = primary_key.to_owned();
    let parts = EntityEmitParts {
        default_sort,
        default_sort_terms,
        has_spatial_fields,
        primary_key,
        primary_key_literals,
        schema_policy_const,
        search_schema_impl,
        searchable_entity_impl,
        where_input_name,
        order_by_name,
        where_input_name_str,
        order_by_name_str,
        struct_name_str,
        is_repository_entity,
        aggregate_field_definition,
        projection_definitions,
        order_field_definition,
        order_by_match_arms,
        semantic_lifetime_value,
        managed_version_field_tokens,
        identity_field_error,
        object_impl,
        semantic_fields,
        computed_object_fields_impl,
        persisted_field_names_impl,
        parameter_types_impl,
        sensitive_json_keys_impl,
    };
    emit_full_entity_traits(ctx, accum, parts)
}
