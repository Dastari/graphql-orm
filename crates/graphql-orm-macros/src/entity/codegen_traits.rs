use super::codegen::{EntityCodegenAccum, EntityCodegenContext};
use super::codegen_emit::EntityEmitParts;
use super::entity_attrs::has_repository_entity_attribute;
use proc_macro2::TokenStream;
use quote::quote;

struct SharedEntityTraits {
    preamble: TokenStream,
    database_entity_impl: TokenStream,
    schema_and_entity_impls: TokenStream,
}

fn emit_shared_entity_traits(
    ctx: &EntityCodegenContext<'_>,
    accum: &EntityCodegenAccum,
    parts: &EntityEmitParts,
    schema_only: bool,
) -> SharedEntityTraits {
    let struct_name = ctx.struct_name;
    let backup_enabled = ctx.backup_enabled;
    let private_delete = ctx.private_delete;
    let append_only = ctx.append_only;
    let retention_policy = &ctx.retention_policy;
    let backup_export_order = &ctx.backup_export_order;
    let backup_restore_order = &ctx.backup_restore_order;
    let entity_description = &ctx.entity_description;
    let entity_classification_tokens = &ctx.entity_classification_tokens;
    let read_policy = &ctx.read_policy;
    let write_policy = &ctx.write_policy;
    let policy_decision_declared = ctx.policy_decision_declared;
    let table_name = &ctx.table_name;
    let rls_impl = &ctx.rls_impl;
    let plural_name = &ctx.plural_name;
    let composite_unique_indexes = &ctx.composite_unique_indexes;
    let hidden_input_member_defs = &ctx.hidden_input_member_defs;
    let relation_readability_impl = &ctx.relation_readability_impl;
    let guarded_update_schema_method = &ctx.guarded_update_schema_method;
    let policy_object_witness = &ctx.policy_object_witness;
    let resolved_type_checks = &ctx.resolved_type_checks;

    let index_defs = &accum.index_defs;
    let columns_array: Vec<&str> = accum.column_names.iter().map(String::as_str).collect();
    let column_defs = &accum.column_defs;
    let constraint_defs = &accum.constraint_defs;
    let relation_metadata_defs = &accum.relation_metadata_defs;
    let repository_field_policy_defs = &accum.repository_field_policy_defs;
    let search_relation_field_checks = &accum.search_relation_field_checks;
    let subscription_field_policy_arms = &accum.subscription_field_policy_arms;
    let relation_target_checks = &accum.relation_target_checks;
    let sort_key_const_asserts = &accum.sort_key_const_asserts;

    let default_sort = &parts.default_sort;
    let default_sort_terms = &parts.default_sort_terms;
    let primary_key = &parts.primary_key;
    let primary_key_literals = &parts.primary_key_literals;
    let schema_policy_const = &parts.schema_policy_const;
    let search_schema_impl = &parts.search_schema_impl;
    let searchable_entity_impl = &parts.searchable_entity_impl;
    let struct_name_str = &parts.struct_name_str;
    let semantic_fields = &parts.semantic_fields;
    let persisted_field_names_impl = &parts.persisted_field_names_impl;
    let parameter_types_impl = &parts.parameter_types_impl;
    let sensitive_json_keys_impl = &parts.sensitive_json_keys_impl;

    let (
        managed_version_method,
        graphql_lifetime_method,
        semantic_record_version,
        computed_object_fields_impl,
        repository_policy_record_method,
    ) = if schema_only {
        (
            quote! {},
            quote! {},
            quote! { ::core::option::Option::None },
            quote! {},
            quote! {},
        )
    } else {
        let managed_version_field_tokens = &parts.managed_version_field_tokens;
        let semantic_lifetime_value = &parts.semantic_lifetime_value;
        let computed = &parts.computed_object_fields_impl;
        (
            quote! {
                fn managed_version_field() -> ::core::option::Option<&'static str> {
                    #managed_version_field_tokens
                }
            },
            quote! {
                fn graphql_lifetime() -> ::core::option::Option<::graphql_orm::graphql::orm::GraphqlEntityLifetimeMetadata> {
                    #semantic_lifetime_value
                }
            },
            accum.semantic_record_version.clone(),
            computed.clone(),
            quote! {
                fn repository_policy_record(
                    &self,
                ) -> ::core::option::Option<&(dyn ::std::any::Any + Send + Sync)> {
                    ::core::option::Option::Some(self)
                }
            },
        )
    };

    let preamble = quote! {
        #(#resolved_type_checks)*
        #relation_readability_impl
        #(#relation_target_checks)*
        #persisted_field_names_impl
        #(#search_relation_field_checks)*
        #rls_impl
        #policy_object_witness
        #search_schema_impl
        #searchable_entity_impl
        #(#sort_key_const_asserts)*
    };

    let database_entity_impl = quote! {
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
    };

    let schema_and_entity_impls = quote! {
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
                    ::std::vec![#(#relation_metadata_defs),*].into_boxed_slice()
                })
            }
        }

        impl ::graphql_orm::graphql::orm::Entity for #struct_name {
            const __GOM_PRIVATE_DELETE: bool = #private_delete;
            const POLICY_DECISION_DECLARED: bool = #policy_decision_declared;

            fn entity_name() -> &'static str {
                #struct_name_str
            }

            #managed_version_method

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

            #graphql_lifetime_method

            fn graphql_semantic_metadata() -> ::core::option::Option<&'static ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata> {
                static METADATA: ::std::sync::OnceLock<
                    ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata
                > = ::std::sync::OnceLock::new();
                ::core::option::Option::Some(METADATA.get_or_init(|| {
                    ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata {
                        generated_input_members: ::std::vec![#(#hidden_input_member_defs),*],
                        entity_name: ::std::string::ToString::to_string(#struct_name_str),
                        description: ::std::string::ToString::to_string(#entity_description),
                        default_classification: #entity_classification_tokens,
                        fields: #semantic_fields.into_boxed_slice(),
                        label_fields: ::std::vec::Vec::new(),
                        record_version: #semantic_record_version,
                    }
                }))
            }

            fn subscription_field_policy(field: &str) -> ::core::option::Option<(&'static str, bool, ::core::option::Option<&'static str>)> {
                match field { #(#subscription_field_policy_arms)* _ => ::core::option::Option::None }
            }
            #computed_object_fields_impl

            fn repository_field_policies() -> &'static [::graphql_orm::graphql::orm::RepositoryFieldPolicyDef] {
                static FIELDS: &[::graphql_orm::graphql::orm::RepositoryFieldPolicyDef] = &[
                    #(#repository_field_policy_defs),*
                ];
                FIELDS
            }
            #sensitive_json_keys_impl
            #repository_policy_record_method
        }

        impl ::graphql_orm::graphql::orm::GraphqlSemanticResultTypeMetadata for #struct_name {
            fn graphql_semantic_result_type(
            ) -> &'static ::graphql_orm::graphql::orm::GraphqlEntitySemanticMetadata {
                <Self as ::graphql_orm::graphql::orm::Entity>
                    ::graphql_semantic_metadata()
                    .expect("GraphQLEntity must emit semantic metadata")
            }
        }
    };

    SharedEntityTraits {
        preamble,
        database_entity_impl,
        schema_and_entity_impls,
    }
}

pub(super) fn emit_schema_only_entity_traits(
    ctx: &EntityCodegenContext<'_>,
    accum: EntityCodegenAccum,
    parts: EntityEmitParts,
) -> syn::Result<TokenStream> {
    let SharedEntityTraits {
        preamble,
        database_entity_impl,
        schema_and_entity_impls,
    } = emit_shared_entity_traits(ctx, &accum, &parts, true);
    let schema_entity_composed = &parts.schema_entity_composed;
    let identity_field_error = &parts.identity_field_error;
    Ok(quote! {
        #schema_entity_composed
        #identity_field_error
        #preamble
        #database_entity_impl
        #schema_and_entity_impls
    })
}

pub(super) fn emit_full_entity_traits(
    ctx: &EntityCodegenContext<'_>,
    accum: EntityCodegenAccum,
    parts: EntityEmitParts,
) -> syn::Result<TokenStream> {
    let SharedEntityTraits {
        preamble: shared_preamble,
        database_entity_impl,
        schema_and_entity_impls,
    } = emit_shared_entity_traits(ctx, &accum, &parts, false);

    let input = ctx.input;
    let struct_name = ctx.struct_name;
    let backend_marker = &ctx.backend_marker;
    let row_type = &ctx.row_type;
    let private_delete_check = &ctx.private_delete_check;
    let helper_import = &ctx.helper_import;
    let placeholder_body = &ctx.placeholder_body;
    let ci_like_body = &ctx.ci_like_body;
    let bool_sql_value_body = &ctx.bool_sql_value_body;
    let spatial_sql_value_body = &ctx.spatial_sql_value_body;
    let current_updated_at_runtime = &ctx.current_updated_at_runtime;
    let field_case_rule = ctx.field_case_rule;
    let has_clock_derived_scalars = ctx.has_clock_derived_scalars;

    let EntityCodegenAccum {
        where_input_fields,
        mut order_by_fields,
        public_order_by_field_count,
        repo_only_filter_identity_checks,
        filter_to_sql,
        filter_to_entity_match,
        filter_is_empty_checks,
        related_prepare,
        related_render,
        related_validate,
        related_present,
        related_clock_checks,
        related_derived_checks,
        related_clock_find,
        closure_stability_checks,
        filter_contains_spatial_checks,
        filter_validation_checks,
        filter_referenced_field_checks,
        from_row_fields,
        order_expression_parameter_arms,
        order_referenced_field_checks,
        order_expression_context_checks,
        relation_order_match_arms,
        relation_order_value_arms,
        relation_order_validate,
        relation_order_present,
        relation_order_prepare,
        derived_scalar_definitions,
        derived_scalar_entity_methods,
        derived_filter_present_checks,
        derived_clock_filter_present_checks,
        derived_order_present_checks,
        derived_order_clock_checks,
        derived_order_sort_arms,
        sort_key_columns,
        sort_key_binds,
        sort_key_pk_binds,
        ..
    } = accum;

    let EntityEmitParts {
        has_spatial_fields,
        where_input_name,
        order_by_name,
        where_input_name_str,
        order_by_name_str,
        is_repository_entity,
        aggregate_field_definition,
        projection_definitions,
        order_field_definition,
        order_by_match_arms,
        identity_field_error,
        object_impl,
        ..
    } = parts;

    let sort_keyed_entity_impl = if sort_key_columns.is_empty() {
        quote! {}
    } else {
        quote! {
            impl ::graphql_orm::graphql::orm::SortKeyedEntity for #struct_name {
                const SORT_KEYS: &'static [::graphql_orm::graphql::orm::SortKeyColumn] = &[
                    #(#sort_key_columns),*
                ];

                fn __gom_sort_key_binds(
                    &self,
                ) -> ::std::vec::Vec<(&'static str, ::graphql_orm::graphql::orm::SqlValue)> {
                    ::std::vec![#(#sort_key_binds),*]
                }

                #[allow(unused_mut)]
                fn __gom_sort_key_primary_key_values(
                    &self,
                ) -> ::graphql_orm::Result<::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>> {
                    let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> =
                        ::std::vec::Vec::new();
                    #(#sort_key_pk_binds)*
                    ::core::result::Result::Ok(bind_values)
                }
            }
        }
    };

    let keyset_filter_identity_impl = if has_repository_entity_attribute(&input.attrs) {
        quote! {}
    } else if repo_only_filter_identity_checks.is_empty() {
        quote! {
            fn keyset_filter_identity(&self) -> ::core::option::Option<::std::string::String> {
                if ::graphql_orm::graphql::orm::DatabaseFilter::is_empty(self) { return ::core::option::Option::None; }
                ::core::option::Option::Some(::graphql_orm::async_graphql::InputType::to_value(self).to_string())
            }
        }
    } else {
        quote! {
            fn keyset_filter_identity(&self) -> ::core::option::Option<::std::string::String> {
                if ::graphql_orm::graphql::orm::DatabaseFilter::is_empty(self) { return ::core::option::Option::None; }
                let public_identity = ::graphql_orm::async_graphql::InputType::to_value(self).to_string();
                let mut __gom_repo_parts = ::std::vec::Vec::new();
                ::graphql_orm::graphql::orm::DatabaseFilter::__gom_append_repo_filter_shape(
                    self,
                    "",
                    &mut __gom_repo_parts,
                );
                if __gom_repo_parts.is_empty() {
                    ::core::option::Option::Some(public_identity)
                } else {
                    ::core::option::Option::Some(::std::format!(
                        "{public_identity}|repo-shape:{}",
                        __gom_repo_parts.join(",")
                    ))
                }
            }

            fn __gom_append_repo_filter_shape(
                &self,
                prefix: &str,
                __gom_repo_parts: &mut ::std::vec::Vec<::std::string::String>,
            ) {
                #(#repo_only_filter_identity_checks)*
                if let ::core::option::Option::Some(ref and_filters) = self.and {
                    for (idx, filter) in and_filters.iter().enumerate() {
                        ::graphql_orm::graphql::orm::DatabaseFilter::__gom_append_repo_filter_shape(
                            filter,
                            &::std::format!("{prefix}and[{idx}]."),
                            __gom_repo_parts,
                        );
                    }
                }
                if let ::core::option::Option::Some(ref or_filters) = self.or {
                    for (idx, filter) in or_filters.iter().enumerate() {
                        ::graphql_orm::graphql::orm::DatabaseFilter::__gom_append_repo_filter_shape(
                            filter,
                            &::std::format!("{prefix}or[{idx}]."),
                            __gom_repo_parts,
                        );
                    }
                }
                if let ::core::option::Option::Some(ref not_filter) = self.not {
                    ::graphql_orm::graphql::orm::DatabaseFilter::__gom_append_repo_filter_shape(
                        not_filter.as_ref(),
                        &::std::format!("{prefix}not."),
                        __gom_repo_parts,
                    );
                }
            }
        }
    };
    let related_storage = if related_prepare.is_empty() {
        quote! {}
    } else {
        quote! {
            /// Request-authorized relation predicates. Internal to generated resolvers.
            #[doc(hidden)]
            #[graphql(skip)]
            pub __gom_related: ::std::collections::BTreeMap<::std::string::String, (::std::vec::Vec<::graphql_orm::graphql::orm::RowBoundSql>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>)>,
            /// Clock-rebindable renderers for prepared relation predicates. Internal to generated resolvers.
            #[doc(hidden)]
            #[graphql(skip)]
            pub __gom_related_clock: ::std::collections::BTreeMap<::std::string::String, ::graphql_orm::graphql::orm::PreparedRelationClock>,
        }
    };
    let related_clear = if related_prepare.is_empty() {
        quote! {}
    } else {
        quote! {
            self.__gom_related.clear();
            self.__gom_related_clock.clear();
        }
    };
    let relation_order_storage = if relation_order_prepare.is_empty() {
        quote! {}
    } else {
        quote! {
            /// Request-authorized relation count expressions. Internal to generated resolvers.
            #[doc(hidden)]
            #[graphql(skip)]
            pub __gom_relation_counts: ::std::collections::BTreeMap<::std::string::String, (::std::string::String, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>)>,
        }
    };
    let relation_order_clear = if relation_order_prepare.is_empty() {
        quote! {}
    } else {
        quote! { self.__gom_relation_counts.clear(); }
    };
    // Repository-only entities strip the GraphQL derives from these helpers.
    // Keep their empty Rust order marker valid. GraphQL entities, however, must
    // supply a nonempty input: operation and cross-entity relation signatures
    // both name this type. Diagnose the owning declaration rather than letting
    // async-graphql's empty-input error cascade through those signatures.
    let empty_order_diagnostic = if public_order_by_field_count == 0
        && !has_repository_entity_attribute(&input.attrs)
    {
        let error = syn::Error::new(
            struct_name.span(),
            format!(
                "GraphQLEntity `{struct_name}` has no orderable fields, but generated query and relation APIs require `{order_by_name_str}`; add #[sortable] to a persisted field (for example the primary key)"
            ),
        ).to_compile_error();
        // This recovery-only field lets dependent expansions type-check, so the
        // macro-owned diagnostic remains the only error. Compilation always
        // fails above; this is never a supported or observable GraphQL input.
        order_by_fields.push(quote! {
            #[doc(hidden)]
            pub __gom_invalid_empty_order: ::core::option::Option<bool>,
        });
        error
    } else {
        quote! {}
    };
    let derived_clock_storage = if has_clock_derived_scalars {
        quote! {
            /// Server-supplied request clock for clock-dependent derived scalar filters.
            /// Internal to generated resolvers and `with_policy_clock`.
            #[doc(hidden)]
            #[graphql(skip)]
            pub __gom_policy_clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock>,
        }
    } else {
        quote! {}
    };
    let derived_clock_methods = if has_clock_derived_scalars {
        quote! {
            /// Bind the server-supplied [`::graphql_orm::graphql::orm::PolicyClock`]
            /// used by clock-dependent derived scalar filters on this input and its
            /// nested `and`/`or`/`not` branches.
            pub fn with_policy_clock(
                mut self,
                clock: ::graphql_orm::graphql::orm::PolicyClock,
            ) -> Self {
                self.__gom_set_policy_clock(clock);
                self
            }

            #[doc(hidden)]
            pub fn __gom_set_policy_clock(
                &mut self,
                clock: ::graphql_orm::graphql::orm::PolicyClock,
            ) {
                self.__gom_policy_clock = ::core::option::Option::Some(clock);
                if let ::core::option::Option::Some(ref mut filters) = self.and {
                    for filter in filters {
                        filter.__gom_set_policy_clock(clock);
                    }
                }
                if let ::core::option::Option::Some(ref mut filters) = self.or {
                    for filter in filters {
                        filter.__gom_set_policy_clock(clock);
                    }
                }
                if let ::core::option::Option::Some(ref mut filter) = self.not {
                    filter.__gom_set_policy_clock(clock);
                }
            }

            fn __gom_find_policy_clock(&self) -> ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock> {
                if let ::core::option::Option::Some(clock) = self.__gom_policy_clock {
                    return ::core::option::Option::Some(clock);
                }
                #(#related_clock_find)*
                if let ::core::option::Option::Some(ref filters) = self.and {
                    for filter in filters {
                        if let ::core::option::Option::Some(clock) = filter.__gom_find_policy_clock() {
                            return ::core::option::Option::Some(clock);
                        }
                    }
                }
                if let ::core::option::Option::Some(ref filters) = self.or {
                    for filter in filters {
                        if let ::core::option::Option::Some(clock) = filter.__gom_find_policy_clock() {
                            return ::core::option::Option::Some(clock);
                        }
                    }
                }
                if let ::core::option::Option::Some(ref filter) = self.not {
                    return filter.__gom_find_policy_clock();
                }
                ::core::option::Option::None
            }
        }
    } else if related_clock_find.is_empty() {
        quote! {
            fn __gom_find_policy_clock(&self) -> ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock> {
                ::core::option::Option::None
            }
        }
    } else {
        quote! {
            fn __gom_find_policy_clock(&self) -> ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock> {
                #(#related_clock_find)*
                if let ::core::option::Option::Some(ref filters) = self.and {
                    for filter in filters {
                        if let ::core::option::Option::Some(clock) = filter.__gom_find_policy_clock() {
                            return ::core::option::Option::Some(clock);
                        }
                    }
                }
                if let ::core::option::Option::Some(ref filters) = self.or {
                    for filter in filters {
                        if let ::core::option::Option::Some(clock) = filter.__gom_find_policy_clock() {
                            return ::core::option::Option::Some(clock);
                        }
                    }
                }
                if let ::core::option::Option::Some(ref filter) = self.not {
                    return filter.__gom_find_policy_clock();
                }
                ::core::option::Option::None
            }
        }
    };
    let derived_clock_prepare = if has_clock_derived_scalars {
        quote! {
            if self.__gom_policy_clock.is_none() && self.__gom_requires_policy_clock() {
                let __gom_clock = ::graphql_orm::graphql::orm::require_policy_clock(ctx)?;
                self.__gom_set_policy_clock(__gom_clock);
            }
        }
    } else {
        quote! {}
    };
    let is_stable_for_closure_body = if closure_stability_checks.is_empty() {
        quote! { true }
    } else {
        quote! {
            true #(&& #closure_stability_checks)*
                && [&self.and, &self.or].into_iter().flatten().flatten().all(Self::is_stable_for_closure)
                && self.not.as_deref().is_none_or(Self::is_stable_for_closure)
        }
    };
    let order_by_prepare_read_body =
        if relation_order_prepare.is_empty() && derived_order_clock_checks.is_empty() {
            quote! {
                let _ = (ctx, budget);
                ::core::result::Result::Ok(())
            }
        } else {
            quote! {
                let _ = (ctx, &budget);
                if ::graphql_orm::graphql::orm::DatabaseOrderBy::requires_policy_clock(self) {
                    let _ = ::graphql_orm::graphql::orm::require_policy_clock(ctx)?;
                }
                #relation_order_clear
                #(#relation_order_prepare)*
                ::core::result::Result::Ok(())
            }
        };
    let validate_without_clock_body =
        if related_validate.is_empty() && filter_validation_checks.is_empty() {
            quote! { ::core::result::Result::Ok(()) }
        } else {
            quote! {
                #(#related_validate)*
                #(#filter_validation_checks)*
                if let ::core::option::Option::Some(filters) = &self.and {
                    for filter in filters {
                        filter.__gom_validate_without_clock()?;
                    }
                }
                if let ::core::option::Option::Some(filters) = &self.or {
                    for filter in filters {
                        filter.__gom_validate_without_clock()?;
                    }
                }
                if let ::core::option::Option::Some(filter) = &self.not {
                    filter.__gom_validate_without_clock()?;
                }
                ::core::result::Result::Ok(())
            }
        };
    let prepare_read_method = if related_prepare.is_empty() && !has_clock_derived_scalars {
        quote! {
            fn __gom_check_budget(
                &self,
                depth: usize,
                budget: &mut ::graphql_orm::graphql::orm::RelationFilterBudget,
            ) -> ::graphql_orm::async_graphql::Result<()> {
                if depth > 8 || !budget.take_node() {
                    return ::core::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::new(
                        ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput).into_graphql_error());
                }
                for filters in [&self.and, &self.or].into_iter().flatten() {
                    for filter in filters { filter.__gom_check_budget(depth + 1, budget)?; }
                }
                if let ::core::option::Option::Some(filter) = self.not.as_deref() {
                    filter.__gom_check_budget(depth + 1, budget)?;
                }
                ::core::result::Result::Ok(())
            }

            pub fn __gom_prepare_read<'a>(
                &'a mut self,
                _ctx: &'a ::graphql_orm::async_graphql::Context<'_>,
                depth: usize,
                budget: &'a mut ::graphql_orm::graphql::orm::RelationFilterBudget,
            ) -> ::std::pin::Pin<::std::boxed::Box<dyn ::std::future::Future<Output = ::graphql_orm::async_graphql::Result<()>> + Send + 'a>> {
                let result = if depth == 0 {
                    ::core::result::Result::Ok(())
                } else {
                    self.__gom_check_budget(depth, budget)
                };
                ::std::boxed::Box::pin(::std::future::ready(result))
            }
        }
    } else {
        quote! {
            pub fn __gom_prepare_read<'a>(
                &'a mut self,
                ctx: &'a ::graphql_orm::async_graphql::Context<'_>,
                depth: usize,
                budget: &'a mut ::graphql_orm::graphql::orm::RelationFilterBudget,
            ) -> ::std::pin::Pin<::std::boxed::Box<dyn ::std::future::Future<Output = ::graphql_orm::async_graphql::Result<()>> + Send + 'a>> {
                ::std::boxed::Box::pin(async move {
                    #derived_clock_prepare
                    if depth == 0 && !self.__gom_has_related_filters() { return ::core::result::Result::Ok(()); }
                    if depth > 8 || !budget.take_node() {
                        return ::core::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::new(
                            ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput).into_graphql_error());
                    }
                    #related_clear
                    #(#related_prepare)*
                    for filters in [&mut self.and, &mut self.or].into_iter().flatten() {
                        for filter in filters { filter.__gom_prepare_read(ctx, depth + 1, budget).await?; }
                    }
                    if let ::core::option::Option::Some(filter) = self.not.as_mut() {
                        filter.__gom_prepare_read(ctx, depth + 1, budget).await?;
                    }
                    if self.__gom_has_related_filters() && self.__gom_contains_spatial_filter() {
                        return ::core::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::new(
                            ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput).into_graphql_error());
                    }
                    ::core::result::Result::Ok(())
                })
            }
        }
    };
    let has_related_filters_body = if related_present.is_empty() {
        quote! { false }
    } else {
        quote! {
            false #(|| #related_present)*
                || self.and.as_ref().is_some_and(|fs| fs.iter().any(Self::__gom_has_related_filters))
                || self.or.as_ref().is_some_and(|fs| fs.iter().any(Self::__gom_has_related_filters))
                || self.not.as_ref().is_some_and(|f| f.__gom_has_related_filters())
        }
    };
    let has_derived_filters_body = if derived_filter_present_checks.is_empty()
        && related_derived_checks.is_empty()
    {
        quote! { false }
    } else {
        quote! {
            false #(|| #derived_filter_present_checks)*
                #(|| #related_derived_checks)*
                || self.and.as_ref().is_some_and(|fs| fs.iter().any(Self::__gom_has_derived_filters))
                || self.or.as_ref().is_some_and(|fs| fs.iter().any(Self::__gom_has_derived_filters))
                || self.not.as_ref().is_some_and(|f| f.__gom_has_derived_filters())
        }
    };
    let requires_policy_clock_body = if derived_clock_filter_present_checks.is_empty()
        && related_clock_checks.is_empty()
    {
        quote! { false }
    } else {
        quote! {
            false #(|| #derived_clock_filter_present_checks)*
                #(|| #related_clock_checks)*
                || self.and.as_ref().is_some_and(|fs| fs.iter().any(Self::__gom_requires_policy_clock))
                || self.or.as_ref().is_some_and(|fs| fs.iter().any(Self::__gom_requires_policy_clock))
                || self.not.as_ref().is_some_and(|f| f.__gom_requires_policy_clock())
        }
    };
    let contains_spatial_filter_body = if filter_contains_spatial_checks.is_empty() {
        quote! { false }
    } else {
        quote! {
            #(#filter_contains_spatial_checks)*

            if let ::core::option::Option::Some(ref and_filters) = self.and {
                if and_filters.iter().any(|filter| filter.__gom_contains_spatial_filter()) {
                    return true;
                }
            }

            if let ::core::option::Option::Some(ref or_filters) = self.or {
                if or_filters.iter().any(|filter| filter.__gom_contains_spatial_filter()) {
                    return true;
                }
            }

            if let ::core::option::Option::Some(ref not_filter) = self.not {
                if not_filter.__gom_contains_spatial_filter() {
                    return true;
                }
            }

            false
        }
    };
    let require_scalar_write_filter_body = if related_present.is_empty()
        && derived_filter_present_checks.is_empty()
        && related_derived_checks.is_empty()
    {
        quote! { ::core::result::Result::Ok(()) }
    } else {
        quote! {
            if self.__gom_has_related_filters() {
                return ::core::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::with_message(
                        ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput,
                        "Related-row filters are not supported for bulk writes",
                ));
            }
            if self.__gom_has_derived_filters() {
                return ::core::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::with_message(
                        ::graphql_orm::graphql::errors::OrmErrorCode::InvalidInput,
                        "Derived scalar filters are not supported for bulk writes",
                ));
            }
            ::core::result::Result::Ok(())
        }
    };
    let derived_clock_validate = if has_clock_derived_scalars {
        quote! {
            if self.__gom_requires_policy_clock() && self.__gom_find_policy_clock().is_none() {
                return ::core::result::Result::Err(
                    ::graphql_orm::graphql::errors::sqlx_error_from_public(
                        ::graphql_orm::graphql::errors::OrmPublicError::new(
                            ::graphql_orm::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                        ).with_internal("request PolicyClock is missing for clock-dependent derived scalar"),
                    )
                );
            }
        }
    } else {
        quote! {}
    };
    let derived_entity_methods_impl = if derived_scalar_entity_methods.is_empty() {
        quote! {}
    } else {
        quote! {
            impl #struct_name {
                #(#derived_scalar_entity_methods)*
            }
        }
    };
    let where_input_definition = {
        let raw = quote! {
            // WhereInput for filtering
            #[derive(Default, Clone, Debug)]
            #[graphql(name = #where_input_name_str, rename_fields = #field_case_rule)]
            pub struct #where_input_name {
                #(#where_input_fields)*
                #related_storage
                #derived_clock_storage

                /// Logical AND of conditions
                pub and: ::core::option::Option<::std::vec::Vec<#where_input_name>>,

                /// Logical OR of conditions
                pub or: ::core::option::Option<::std::vec::Vec<#where_input_name>>,

                /// Logical NOT of condition
                pub not: ::core::option::Option<::std::boxed::Box<#where_input_name>>,
            }
        };
        if is_repository_entity {
            raw
        } else {
            crate::input_object::input_object(raw)
        }
    };
    let order_by_definition = {
        let raw = quote! {
            // OrderByInput for sorting
            #[derive(Default, Clone, Debug)]
            #[graphql(name = #order_by_name_str, rename_fields = #field_case_rule)]
            pub struct #order_by_name {
                #(#order_by_fields)*
                #relation_order_storage
            }
        };
        if is_repository_entity {
            raw
        } else {
            crate::input_object::input_object(raw)
        }
    };
    let spatial_helpers = if has_spatial_fields {
        quote! {
            pub(crate) fn __gom_spatial_geojson_expr(
                placeholder: &str,
                srid: i32,
            ) -> ::std::string::String {
                ::graphql_orm::graphql::orm::SqlDialect::spatial_geojson_expr(
                    &<#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT,
                    placeholder,
                    srid,
                )
            }

            pub(crate) fn __gom_spatial_predicate(
                predicate: ::graphql_orm::graphql::orm::SpatialPredicate,
                column: &str,
                geometry_expr: &str,
            ) -> ::std::string::String {
                ::graphql_orm::graphql::orm::SqlDialect::spatial_predicate(
                    &<#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT,
                    predicate,
                    column,
                    geometry_expr,
                )
            }

            pub(crate) fn __gom_supports_native_spatial_predicates() -> bool {
                <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT
                    .supports_native_spatial_predicates()
            }

            pub(crate) fn __gom_spatial_sql_value<E>(
                value: &::graphql_orm::serde_json::Value,
                spatial: ::graphql_orm::graphql::orm::SpatialColumnDef,
            ) -> ::core::result::Result<::graphql_orm::graphql::orm::SqlValue, E>
            where
                E: ::graphql_orm::graphql::orm::OrmResultError,
            {
                #spatial_sql_value_body
            }
        }
    } else {
        quote! {}
    };

    // DatabaseOrderBy already wraps to_sql_order in an unbound SortExpression.
    // Only parameter providers, derived scalars and relation counts need the
    // extra renderers for binds, clocks or request-specific validation.
    let sort_expression_overrides = if order_expression_parameter_arms.is_empty()
        && derived_order_sort_arms.is_empty()
        && relation_order_match_arms.is_empty()
    {
        quote! {}
    } else {
        quote! {
            fn to_sort_expression(&self) -> ::core::option::Option<::graphql_orm::graphql::orm::SortExpression> {
                let mut parts: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                #[allow(unused_mut)]
                let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                let _gom_clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock> = ::core::option::Option::None;
                #(#order_by_match_arms)*
                #(#derived_order_sort_arms)*
                #(#relation_order_match_arms)*
                #(#relation_order_value_arms)*
                if parts.is_empty() {
                    ::core::option::Option::None
                } else {
                    ::core::option::Option::Some(::graphql_orm::graphql::orm::SortExpression {
                        clause: parts.join(", "),
                        values,
                    })
                }
            }

            fn to_sort_expression_at_clock(
                &self,
                clock: ::graphql_orm::graphql::orm::PolicyClock,
            ) -> ::core::option::Option<::graphql_orm::graphql::orm::SortExpression> {
                let mut parts: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                #[allow(unused_mut)]
                let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                let _gom_clock = ::core::option::Option::Some(clock);
                #(#order_by_match_arms)*
                #(#derived_order_sort_arms)*
                #(#relation_order_match_arms)*
                #(#relation_order_value_arms)*
                if parts.is_empty() {
                    ::core::option::Option::None
                } else {
                    ::core::option::Option::Some(::graphql_orm::graphql::orm::SortExpression {
                        clause: parts.join(", "),
                        values,
                    })
                }
            }

            fn to_sort_expression_with_context(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
            ) -> ::graphql_orm::async_graphql::Result<
                ::core::option::Option<::graphql_orm::graphql::orm::SortExpression>
            > {
                ::graphql_orm::graphql::orm::DatabaseOrderBy::validate_order(self)
                    .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                let _gom_clock = if ::graphql_orm::graphql::orm::DatabaseOrderBy::requires_policy_clock(self) {
                    ::core::option::Option::Some(::graphql_orm::graphql::orm::require_policy_clock(ctx)?)
                } else {
                    ::graphql_orm::graphql::orm::policy_clock_from_context(ctx)
                };
                let mut parts: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                #[allow(unused_mut)]
                let mut values = ::std::vec::Vec::new();
                #(#order_by_match_arms)*
                #(#order_expression_parameter_arms)*
                #(#derived_order_sort_arms)*
                #(#relation_order_match_arms)*
                #(#relation_order_value_arms)*
                if parts.is_empty() {
                    ::core::result::Result::Ok(::core::option::Option::None)
                } else {
                    ::core::result::Result::Ok(::core::option::Option::Some(::graphql_orm::graphql::orm::SortExpression {
                        clause: parts.join(", "),
                        values,
                    }))
                }
            }
        }
    };

    Ok(quote! {
        #empty_order_diagnostic
        #shared_preamble
        #projection_definitions
        #aggregate_field_definition
        #(#derived_scalar_definitions)*
        #derived_entity_methods_impl

        #where_input_definition

        #order_by_definition

        #order_field_definition

        /// Ordering precedence: one value with several fields set sorts in the
        /// entity's field **declaration** order, because a struct literal carries
        /// no field order. A GraphQL client passes a list of single-field values
        /// for an ordered sort; Rust code chains one `order_by` call per field or
        /// uses `order_by_fields` with the generated `OrderField` enum.
        impl #order_by_name {
            /// Authorize relation count ordering under the current request.
            /// Each count covers only target rows the request may read; callback
            /// or residual target policies fail closed.
            #[doc(hidden)]
            pub async fn __gom_prepare_read(
                &mut self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
                budget: &mut ::graphql_orm::graphql::orm::RelationFilterBudget,
            ) -> ::graphql_orm::async_graphql::Result<()> {
                #order_by_prepare_read_body
            }
        }

        #object_impl
        #identity_field_error

        impl ::graphql_orm::graphql::orm::DatabaseOrderBy for #order_by_name {
            fn to_sql_order(&self) -> ::core::option::Option<::std::string::String> {
                let mut parts: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                #[allow(unused_mut, unused_variables)]
                let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                let _gom_clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock> = ::core::option::Option::None;
                #(#order_by_match_arms)*
                #(#derived_order_sort_arms)*
                #(#relation_order_match_arms)*
                if parts.is_empty() {
                    ::core::option::Option::None
                } else {
                    ::core::option::Option::Some(parts.join(", "))
                }
            }

            fn requires_context(&self) -> bool {
                false #(|| #order_expression_context_checks)* #(|| #relation_order_present)*
            }

            fn requires_policy_clock(&self) -> bool {
                false #(|| #derived_order_clock_checks)*
            }

            fn has_derived_orders(&self) -> bool {
                false #(|| #derived_order_present_checks)*
            }

            fn validate_order(&self) -> ::graphql_orm::Result<()> {
                #(#relation_order_validate)*
                ::core::result::Result::Ok(())
            }

            fn referenced_fields(&self) -> ::std::vec::Vec<&'static str> {
                #[allow(unused_mut)]
                let mut fields = ::std::vec::Vec::new();
                #(#order_referenced_field_checks)*
                fields
            }

            #sort_expression_overrides
        }

        impl ::graphql_orm::graphql::orm::ReadVisibilityFilter for #where_input_name {
            fn entity_type_id() -> ::std::any::TypeId { ::std::any::TypeId::of::<#struct_name>() }
            fn backend() -> ::graphql_orm::graphql::orm::DatabaseBackend { <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT }
            fn is_stable_for_closure(&self) -> bool {
                #is_stable_for_closure_body
            }
            fn __gom_row_bound_filter(&self) -> ::core::option::Option<::graphql_orm::graphql::orm::RowBoundFilter> {
                // The filter renders its own conditions for the row it is
                // given: no row name is substituted into its SQL (#796).
                let filter = self.clone();
                ::core::option::Option::Some(::graphql_orm::graphql::orm::RowBoundFilter::new(move |row| {
                    filter.__gom_sql_conditions(false, ::core::option::Option::Some(row), filter.__gom_find_policy_clock())
                }))
            }
            fn __gom_row_bound_filter_at_clock(
                &self,
                clock: ::graphql_orm::graphql::orm::PolicyClock,
            ) -> ::core::option::Option<::graphql_orm::graphql::orm::RowBoundFilter> {
                let filter = self.clone();
                ::core::option::Option::Some(::graphql_orm::graphql::orm::RowBoundFilter::new(move |row| {
                    filter.__gom_sql_conditions(false, ::core::option::Option::Some(row), ::core::option::Option::Some(clock))
                }))
            }
            fn table_name() -> ::core::option::Option<&'static str> {
                ::core::option::Option::Some(<#struct_name as ::graphql_orm::graphql::orm::DatabaseEntity>::TABLE_NAME)
            }
        }

        impl ::graphql_orm::graphql::orm::DatabaseFilter for #where_input_name {
            fn validate(&self) -> ::graphql_orm::Result<()> {
                self.__gom_validate_without_clock()?;
                #derived_clock_validate
                ::core::result::Result::Ok(())
            }

            fn validate_without_clock(&self) -> ::graphql_orm::Result<()> {
                self.__gom_validate_without_clock()
            }

            fn requires_policy_clock(&self) -> bool {
                self.__gom_requires_policy_clock()
            }

            fn has_derived_filters(&self) -> bool {
                self.__gom_has_derived_filters()
            }

            fn policy_clock(&self) -> ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock> {
                self.__gom_find_policy_clock()
            }

            fn to_sql_conditions(&self) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                self.__gom_sql_conditions(false, ::core::option::Option::None, self.__gom_find_policy_clock())
            }

            fn to_sql_conditions_at_clock(
                &self,
                clock: ::graphql_orm::graphql::orm::PolicyClock,
            ) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                self.__gom_sql_conditions(false, ::core::option::Option::None, ::core::option::Option::Some(clock))
            }

            fn to_sql_search_conditions(
                &self,
                backend: ::graphql_orm::graphql::orm::DatabaseBackend,
                table: &str,
            ) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                self.__gom_sql_conditions(self.requires_in_memory_filtering(backend), ::core::option::Option::Some(table), self.__gom_find_policy_clock())
            }

            fn to_sql_search_conditions_at_clock(
                &self,
                backend: ::graphql_orm::graphql::orm::DatabaseBackend,
                table: &str,
                clock: ::graphql_orm::graphql::orm::PolicyClock,
            ) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                self.__gom_sql_conditions(self.requires_in_memory_filtering(backend), ::core::option::Option::Some(table), ::core::option::Option::Some(clock))
            }

            fn is_empty(&self) -> bool {
                self.__gom_is_empty()
            }

            #keyset_filter_identity_impl

            fn has_request_authorized_predicates(&self) -> bool {
                self.__gom_has_related_filters()
                    && self.__gom_validate_without_clock().is_ok()
            }

            fn referenced_fields(&self) -> ::std::vec::Vec<&'static str> {
                let mut fields = ::std::vec::Vec::new();
                #(#filter_referenced_field_checks)*
                if let ::core::option::Option::Some(and_filters) = &self.and {
                    for filter in and_filters {
                        fields.extend(
                            ::graphql_orm::graphql::orm::DatabaseFilter::referenced_fields(filter)
                        );
                    }
                }
                if let ::core::option::Option::Some(or_filters) = &self.or {
                    for filter in or_filters {
                        fields.extend(
                            ::graphql_orm::graphql::orm::DatabaseFilter::referenced_fields(filter)
                        );
                    }
                }
                if let ::core::option::Option::Some(filter) = &self.not {
                    fields.extend(
                        ::graphql_orm::graphql::orm::DatabaseFilter::referenced_fields(filter.as_ref())
                    );
                }
                fields.sort_unstable();
                fields.dedup();
                fields
            }

            fn requires_in_memory_filtering(
                &self,
                backend: ::graphql_orm::graphql::orm::DatabaseBackend,
            ) -> bool {
                !backend.supports_native_spatial_predicates() && self.__gom_contains_spatial_filter()
            }

            fn to_sql_prefilter_conditions(
                &self,
                backend: ::graphql_orm::graphql::orm::DatabaseBackend,
            ) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                if !self.requires_in_memory_filtering(backend) {
                    return self.to_sql_conditions();
                }
                self.__gom_to_sql_prefilter_conditions(self.__gom_find_policy_clock())
            }

            fn to_sql_prefilter_conditions_at_clock(
                &self,
                backend: ::graphql_orm::graphql::orm::DatabaseBackend,
                clock: ::graphql_orm::graphql::orm::PolicyClock,
            ) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                if !self.requires_in_memory_filtering(backend) {
                    return self.to_sql_conditions_at_clock(clock);
                }
                self.__gom_to_sql_prefilter_conditions(::core::option::Option::Some(clock))
            }

            fn matches_entity(
                &self,
                entity: &(dyn ::std::any::Any + Send + Sync),
            ) -> ::graphql_orm::Result<bool> {
                let calendar_today = ::graphql_orm::graphql::orm::CalendarDate::today_utc();
                self.matches_entity_at(entity, calendar_today)
            }

            fn matches_entity_at(
                &self,
                entity: &(dyn ::std::any::Any + Send + Sync),
                calendar_today: ::graphql_orm::graphql::orm::CalendarDate,
            ) -> ::graphql_orm::Result<bool> {
                self.matches_entity_at_clock(entity, calendar_today, self.__gom_find_policy_clock())
            }

            fn matches_entity_at_clock(
                &self,
                entity: &(dyn ::std::any::Any + Send + Sync),
                calendar_today: ::graphql_orm::graphql::orm::CalendarDate,
                clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock>,
            ) -> ::graphql_orm::Result<bool> {
                let entity = entity.downcast_ref::<#struct_name>().ok_or_else(|| {
                    ::graphql_orm::sqlx::Error::Decode(::std::boxed::Box::new(::std::io::Error::new(
                        ::std::io::ErrorKind::InvalidData,
                        concat!("in-memory filter entity type mismatch for ", stringify!(#struct_name)),
                    )))
                })?;
                ::core::result::Result::Ok(self.__gom_matches_entity(entity, calendar_today, clock)? == ::core::option::Option::Some(true))
            }
        }

        impl #where_input_name {
            #derived_clock_methods

            fn __gom_validate_without_clock(&self) -> ::graphql_orm::Result<()> {
                #validate_without_clock_body
            }

            /// Resolve related-row predicates under the current request authority.
            /// Relation filters require complete SQL visibility and reject residual row policies.
            #[doc(hidden)]
            /// Bind the request [`PolicyClock`] for clock-dependent derived scalar
            /// filters without preparing nested related-row predicates. Used by
            /// generated relation-field `where` resolvers so nested relation
            /// filters on relation fields continue to be refused by `validate()`.
            #[doc(hidden)]
            pub fn __gom_prepare_policy_clock(
                &mut self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
            ) -> ::graphql_orm::async_graphql::Result<()> {
                let _ = ctx;
                if !self.__gom_has_related_filters() {
                    #derived_clock_prepare
                }
                ::core::result::Result::Ok(())
            }

            #prepare_read_method
            #[doc(hidden)]
            pub(crate) fn __gom_require_scalar_write_filter(&self) -> ::std::result::Result<(), ::graphql_orm::graphql::errors::OrmPublicError> {
                #require_scalar_write_filter_body
            }

            fn __gom_has_related_filters(&self) -> bool {
                #has_related_filters_body
            }

            fn __gom_has_derived_filters(&self) -> bool {
                #has_derived_filters_body
            }

            fn __gom_requires_policy_clock(&self) -> bool {
                #requires_policy_clock_body
            }

            fn __gom_to_sql_prefilter_conditions(
                &self,
                _gom_clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock>,
            ) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                self.__gom_sql_conditions(true, ::core::option::Option::None, _gom_clock)
            }

            /// The filter's conditions, each column qualified by the row
            /// `_gom_table` names when it is given, or unqualified.
            fn __gom_sql_conditions(
                &self,
                _gom_spatial_prefilter: bool,
                _gom_table: ::core::option::Option<&str>,
                _gom_clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock>,
            ) -> (::std::vec::Vec<::std::string::String>, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
                let _ = &_gom_clock;
                if self.__gom_validate_without_clock().is_err()
                    || (self.__gom_requires_policy_clock() && _gom_clock.is_none())
                {
                    return (::std::vec!["1 = 0".to_owned()], ::std::vec::Vec::new());
                }
                let mut conditions = ::std::vec::Vec::new();
                let mut values = ::std::vec::Vec::new();

                #(#related_render)*
                #(#filter_to_sql)*

                // Handle And
                if let ::core::option::Option::Some(ref and_filters) = self.and {
                    for filter in and_filters {
                        let (sub_conds, sub_vals) = filter.__gom_sql_conditions(_gom_spatial_prefilter, _gom_table, _gom_clock);
                        conditions.extend(sub_conds);
                        values.extend(sub_vals);
                    }
                }

                if !_gom_spatial_prefilter {
                    // Handle Or
                    if let ::core::option::Option::Some(ref or_filters) = self.or {
                        let mut or_parts = ::std::vec::Vec::new();
                        for filter in or_filters {
                            let (sub_conds, sub_vals) = filter.__gom_sql_conditions(_gom_spatial_prefilter, _gom_table, _gom_clock);
                            // An empty branch is true. Keep it explicit so earlier
                            // binds retain their numbered placeholder positions.
                            // Balanced, so a long list stays shallow for
                            // the SQL parser; order and binds are unchanged.
                            or_parts.push(if sub_conds.is_empty() {
                                "1 = 1".to_owned()
                            } else {
                                ::graphql_orm::graphql::orm::join_conditions_balanced(&sub_conds, " AND ")
                            });
                            values.extend(sub_vals);
                        }
                        conditions.push(if or_parts.is_empty() {
                            "1 = 0".to_owned()
                        } else {
                            ::std::format!("({})", ::graphql_orm::graphql::orm::join_conditions_balanced(&or_parts, " OR "))
                        });
                    }

                    // Handle Not
                    if let ::core::option::Option::Some(ref not_filter) = self.not {
                        let (sub_conds, sub_vals) = not_filter.__gom_sql_conditions(_gom_spatial_prefilter, _gom_table, _gom_clock);
                        if !sub_conds.is_empty() {
                            conditions.push(::std::format!(
                                "NOT ({})",
                                ::graphql_orm::graphql::orm::join_conditions_balanced(&sub_conds, " AND ")
                            ));
                            values.extend(sub_vals);
                        }
                    }

                }
                (conditions, values)
            }

            fn __gom_is_empty(&self) -> bool {
                #(#filter_is_empty_checks)*

                if let ::core::option::Option::Some(ref and_filters) = self.and {
                    if and_filters.iter().any(|filter| !filter.__gom_is_empty()) {
                        return false;
                    }
                }

                if let ::core::option::Option::Some(ref or_filters) = self.or {
                    if or_filters.is_empty() || or_filters.iter().any(|filter| !filter.__gom_is_empty()) {
                        return false;
                    }
                }

                if let ::core::option::Option::Some(ref not_filter) = self.not {
                    if !not_filter.__gom_is_empty() {
                        return false;
                    }
                }

                true
            }

            fn __gom_contains_spatial_filter(&self) -> bool {
                #contains_spatial_filter_body
            }

            fn __gom_matches_entity(
                &self,
                entity: &#struct_name,
                calendar_today: ::graphql_orm::graphql::orm::CalendarDate,
                _gom_clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock>,
            ) -> ::graphql_orm::Result<::core::option::Option<bool>> {
                let _ = &_gom_clock;
                // Refuse the entire tree: Or/Not must not turn an unsupported
                // relation predicate into a successful in-memory match.
                if self.__gom_has_related_filters() { return ::core::result::Result::Ok(::core::option::Option::None); }
                let mut _gom_unknown = false;
                #(#filter_to_entity_match)*

                if let ::core::option::Option::Some(ref and_filters) = self.and {
                    for filter in and_filters {
                        match filter.__gom_matches_entity(entity, calendar_today, _gom_clock)? {
                            ::core::option::Option::Some(true) => {}
                            ::core::option::Option::Some(false) => return ::core::result::Result::Ok(::core::option::Option::Some(false)),
                            ::core::option::Option::None => _gom_unknown = true,
                        }
                    }
                }

                if let ::core::option::Option::Some(ref or_filters) = self.or {
                    let mut matched = false;
                    let mut unknown = false;
                    for filter in or_filters {
                        match filter.__gom_matches_entity(entity, calendar_today, _gom_clock)? {
                            ::core::option::Option::Some(true) => {
                                matched = true;
                                break;
                            }
                            ::core::option::Option::Some(false) => {}
                            ::core::option::Option::None => unknown = true,
                        }
                    }
                    if !matched {
                        if unknown {
                            _gom_unknown = true;
                        } else {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }

                if let ::core::option::Option::Some(ref not_filter) = self.not {
                    match not_filter.__gom_matches_entity(entity, calendar_today, _gom_clock)? {
                        ::core::option::Option::Some(true) => return ::core::result::Result::Ok(::core::option::Option::Some(false)),
                        ::core::option::Option::Some(false) => {}
                        ::core::option::Option::None => _gom_unknown = true,
                    }
                }

                ::core::result::Result::Ok(if _gom_unknown { ::core::option::Option::None } else { ::core::option::Option::Some(true) })
            }
        }

        #database_entity_impl

        impl #struct_name {
            pub(crate) fn __gom_placeholder(index: usize) -> ::std::string::String {
                #placeholder_body
            }

            pub(crate) fn __gom_ci_like(column: &str, placeholder: &str) -> ::std::string::String {
                #ci_like_body
            }

            #spatial_helpers

            pub(crate) fn __gom_bool_sql_value(value: bool) -> ::graphql_orm::graphql::orm::SqlValue {
                #bool_sql_value_body
            }

            pub(crate) fn __gom_current_updated_at_expr() -> &'static str {
                #current_updated_at_runtime
            }

        }

        #schema_and_entity_impls

        #sort_keyed_entity_impl

        impl ::graphql_orm::graphql::orm::FromSqlRow<#backend_marker> for #struct_name {
            #private_delete_check
            fn from_row(row: &#row_type) -> ::graphql_orm::Result<Self> {
                #helper_import

                ::core::result::Result::Ok(Self {
                    #(#from_row_fields)*
                })
            }
        }
    })
}
