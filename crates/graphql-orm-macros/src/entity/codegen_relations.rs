use super::codegen::{EntityCodegenAccum, EntityCodegenContext};
use super::entity_attrs::has_repository_entity_attribute;
use super::helpers::{
    default_relation_source_field, relation_change_propagation_tokens,
    relation_delete_policy_tokens, relation_target_ident, rust_ident_from_graphql_name,
    search_weight_tokens, semantic_classification_rank, semantic_classification_tokens,
    validate_relation_delete_policy,
};
use super::metadata::{FieldMetadata, ParsedField};
use super::policy_rls::option_lit_tokens;
use super::projections::projection_lookup_sql_value;
use super::sql_types::{is_option_type, is_vec_type};
use super::visibility::{
    graphql_output_is_statically_readable, graphql_relation_target_checks,
    relation_generated_output_is_statically_readable, relation_key_disclosure_mask,
    relation_key_visibility_tokens, scalar_output_is_readable, validate_graphql_relation_keys,
};
use crate::backend::{backend_dialect_tokens, backend_render_identifier_path};
use crate::naming::graphql_field_name;
use crate::relationship_contract::GeneratedRelationshipArgumentContract;
use quote::quote;
use syn::spanned::Spanned;

pub(super) fn collect_relation_or_skipped_field(
    ctx: &EntityCodegenContext<'_>,
    parsed_fields: &[ParsedField],
    field: &syn::Field,
    field_name: &syn::Ident,
    field_type: &syn::Type,
    field_meta: &FieldMetadata,
    accum: &mut EntityCodegenAccum,
) -> syn::Result<()> {
    let input = ctx.input;
    let struct_name = ctx.struct_name;
    let backend = ctx.backend;
    let backend_marker = &ctx.backend_marker;
    let entity_name_lit = &ctx.entity_name_lit;
    let schema_only = ctx.schema_only;
    let schema_only_override = ctx.schema_only_override;
    let graphql_rename_fields = ctx.entity_meta.graphql_rename_fields.as_deref();
    let serde_rename_all = ctx.entity_meta.serde_rename_all.as_deref();
    let entity_classification = ctx.entity_classification.as_str();
    let legacy_graphql_complex = ctx.legacy_graphql_complex;
    let owns_graphql_output = ctx.owns_graphql_output;
    let relation_certified_columns = &ctx.relation_certified_columns;

    let EntityCodegenAccum {
        where_input_fields,
        order_by_fields,
        public_order_by_field_count,
        repo_only_filter_identity_checks,
        filter_is_empty_checks,
        related_prepare,
        related_render,
        related_validate,
        related_present,
        related_clock_checks,
        related_derived_checks,
        related_clock_find,
        closure_stability_checks,
        from_row_fields,
        relation_metadata_defs,
        search_relation_defs,
        search_relation_policy_tokens,
        relation_order_match_arms,
        relation_order_value_arms,
        relation_order_validate,
        relation_order_present,
        relation_order_prepare,
        order_by_graphql_names,
        order_by_rust_names,
        search_relation_field_checks,
        search_relation_traversal_checks,
        search_relation_hit_checks,
        semantic_field_defs,
        relation_target_checks,
        ..
    } = accum;

    if field_meta.is_relation {
        validate_relation_delete_policy(struct_name, field, field_meta, parsed_fields)?;
        let emits_foreign_key = field_meta
            .relation_emit_foreign_key
            .unwrap_or(!field_meta.relation_multiple);
        if (field_meta.relation_source_condition.is_some()
            || field_meta.relation_target_condition.is_some())
            && emits_foreign_key
        {
            return Err(syn::Error::new_spanned(
                field,
                "conditional relations require `emit_fk = false` because they do not describe an unconditional physical foreign key",
            ));
        }
        let rust_name = field_name.to_string();
        let unraw_rust_name = rust_name
            .strip_prefix("r#")
            .unwrap_or(&rust_name)
            .to_owned();
        let graphql_name = graphql_field_name(
            field_meta,
            &rust_name,
            graphql_rename_fields,
            serde_rename_all,
        );
        let target_type = field_meta
            .relation_target
            .clone()
            .unwrap_or_else(|| "Unknown".to_string());
        let target_span = field_meta
            .relation_target_span
            .unwrap_or_else(|| field.span());
        if field_meta.graphql_readable() {
            let description = field_meta
                .description
                .as_deref()
                // Field metadata supplies a description or a generated fallback.
                .expect("field descriptions are resolved during parsing");
            let is_multiple = field_meta.relation_multiple;
            let classification = field_meta
                .classification
                .as_deref()
                .unwrap_or(entity_classification);
            if semantic_classification_rank(classification)
                < semantic_classification_rank(entity_classification)
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "field classification cannot weaken its entity classification",
                ));
            }
            let classification_tokens =
                semantic_classification_tokens(classification, field.span())?;
            let export_tokens = if field_meta.non_exportable || classification == "secret" {
                quote! { ::graphql_orm::graphql::orm::GraphqlSemanticExport::NeverExport }
            } else {
                quote! { ::graphql_orm::graphql::orm::GraphqlSemanticExport::Exportable }
            };
            let relationship_type = if is_multiple {
                quote! {
                    ::graphql_orm::graphql::orm::GraphqlSemanticTypeRef::list(
                        false,
                        ::core::option::Option::Some(::graphql_orm::graphql::orm::PaginationConfig::DEFAULT_MAX_LIMIT as u32),
                        ::graphql_orm::graphql::orm::GraphqlSemanticTypeRef::named(
                            #target_type,
                            ::graphql_orm::graphql::orm::GraphqlSemanticTypeKind::Object,
                            false,
                        ),
                    )
                }
            } else {
                quote! {
                    ::graphql_orm::graphql::orm::GraphqlSemanticTypeRef::named(
                        #target_type,
                        ::graphql_orm::graphql::orm::GraphqlSemanticTypeKind::Object,
                        true,
                    )
                }
            };
            let cardinality = if is_multiple {
                quote! { ::graphql_orm::graphql::orm::GraphqlSemanticRelationshipCardinality::Many }
            } else {
                quote! { ::graphql_orm::graphql::orm::GraphqlSemanticRelationshipCardinality::One }
            };
            let (relationship_arguments, collection_bound) = if is_multiple {
                let contract = GeneratedRelationshipArgumentContract::to_many(
                    &relation_target_ident(&target_type, target_span)?,
                );
                let page_name = contract.page_name().to_owned();
                (
                    contract.semantic_descriptors(),
                    quote! {
                        ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlSemanticCollectionBound::pageable(#page_name))
                    },
                )
            } else {
                (
                    quote! { ::std::vec![] },
                    quote! { ::core::option::Option::None },
                )
            };
            let has_field_policy = field_meta.read_policy.is_some();
            semantic_field_defs.push(quote! {
                        ::graphql_orm::graphql::orm::GraphqlSemanticFieldMetadata {
                            field_name: ::std::string::ToString::to_string(#graphql_name),
                            description: ::std::string::ToString::to_string(#description),
                            type_ref: #relationship_type,
                            selectable: true,
                            filter_operators: ::std::vec![],
                            filter_input: ::core::option::Option::None,
                            sortable: false,
                            groupable: false,
                            aggregate_operators: ::std::vec![],
                            aggregate_value_kind: ::core::option::Option::None,
                            relationship: ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlSemanticRelationshipDescriptor {
                                target: ::std::string::ToString::to_string(#target_type),
                                cardinality: #cardinality,
                                arguments: #relationship_arguments,
                                collection_bound: #collection_bound,
                            }),
                            classification: #classification_tokens,
                            export: #export_tokens,
                            has_field_policy: #has_field_policy,
                        }
                    });
        }
        let source_columns = field_meta.relation_from_fields.clone().unwrap_or_else(|| {
            vec![
                field_meta
                    .relation_from
                    .clone()
                    .unwrap_or_else(|| default_relation_source_field(parsed_fields)),
            ]
        });
        let target_columns = field_meta.relation_to_fields.clone().unwrap_or_else(|| {
            vec![
                field_meta
                    .relation_to
                    .clone()
                    .unwrap_or_else(|| "unknown_id".to_string()),
            ]
        });
        if source_columns.len() != target_columns.len() {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "Relation '{}' has {} source key part(s) but {} target key part(s)",
                    rust_name,
                    source_columns.len(),
                    target_columns.len()
                ),
            ));
        }
        for source_column in &source_columns {
            if !parsed_fields.iter().any(|parsed| {
                parsed
                    .field
                    .ident
                    .as_ref()
                    .is_some_and(|ident| ident == source_column)
            }) {
                return Err(syn::Error::new_spanned(
                    field,
                    format!(
                        "Relation '{}' references unknown source field '{}' on '{}'",
                        rust_name, source_column, struct_name
                    ),
                ));
            }
        }
        let key_disclosures = relation_key_disclosure_mask(
            field_meta,
            parsed_fields,
            &source_columns,
            &target_columns,
        )?;
        if !field_meta.relation_hidden_source_keys.is_empty()
            && (schema_only
                || has_repository_entity_attribute(&input.attrs)
                || ctx.entity_meta.changed_source_companion.is_some())
        {
            return Err(syn::Error::new_spanned(
                field,
                "hidden_source_key requires a GraphQL entity with its own write source",
            ));
        }
        if !schema_only_override && !has_repository_entity_attribute(&input.attrs) {
            validate_graphql_relation_keys(
                backend,
                struct_name,
                field,
                field_meta,
                parsed_fields,
                &source_columns,
                &target_columns,
                &key_disclosures,
                relation_certified_columns,
            )?;
            relation_target_checks.push(graphql_relation_target_checks(
                backend,
                struct_name,
                field,
                field_meta,
                parsed_fields,
                &target_columns,
                &key_disclosures,
            )?);
        }
        let source_column = source_columns
            .first()
            .cloned()
            .unwrap_or_else(|| default_relation_source_field(parsed_fields));
        let target_column = target_columns
            .first()
            .cloned()
            .unwrap_or_else(|| "unknown_id".to_string());
        let source_columns_tokens = source_columns.iter().collect::<Vec<_>>();
        let target_columns_tokens = target_columns.iter().collect::<Vec<_>>();
        let is_multiple = field_meta.relation_multiple;
        let emit_foreign_key = field_meta.relation_emit_foreign_key.unwrap_or(!is_multiple);
        let on_delete =
            relation_delete_policy_tokens(field_meta.relation_on_delete.as_deref(), field.span())?;
        let propagate_change = relation_change_propagation_tokens(
            field_meta.relation_propagate_change.as_deref(),
            field.span(),
        )?;
        let search_fields_tokens = if let Some(search_relation) = &field_meta.search_relation {
            if !field_meta.graphql_readable() {
                return Err(syn::Error::new_spanned(
                    field,
                    "search_relation requires a GraphQL-readable relation",
                ));
            }
            let is_repository_entity = has_repository_entity_attribute(&input.attrs);
            if owns_graphql_output {
                return Err(syn::Error::new_spanned(
                    field,
                    format!(
                        "search_relation relation `{graphql_name}` of `{struct_name}` is not exposed on the generated GraphQL object; derive `SimpleObject` and `GraphQLRelations` with `#[graphql(complex)]` (and `#[graphql(skip)]` on the relation field), or remove `search_relation`"
                    ),
                ));
            }
            let relation_delegated_readable =
                graphql_output_is_statically_readable(field, field_meta, false, &input.attrs, true);
            let relation_generated_readable = !is_repository_entity
                && relation_generated_output_is_statically_readable(
                    field,
                    field_meta,
                    &input.attrs,
                    true,
                );
            if !relation_delegated_readable && !relation_generated_readable {
                return Err(syn::Error::new_spanned(
                    field,
                    format!(
                        "search_relation relation `{graphql_name}` of `{struct_name}` is hidden or guarded in GraphQL output; remove the output restriction or remove `search_relation`"
                    ),
                ));
            }
            if !relation_delegated_readable {
                let unexposed = format!(
                    "search_relation relation `{graphql_name}` of `{struct_name}` is not exposed in GraphQL output; derive `GraphQLRelations` (and mount `#[graphql_complex_object]` without custom options when using `compose_complex_object`), expose the field on an externally owned output, or remove `search_relation`"
                );
                search_relation_field_checks.push(::quote::quote_spanned! {field.span()=>
                    const _: () = {
                        #[allow(dead_code)]
                        trait OutputFallback {
                            const __GOM_EXPOSED_RELATION_FIELDS: &'static [&'static str] = &[];
                        }
                        impl<T> OutputFallback for T {}
                        ::std::assert!(
                            ::graphql_orm::graphql::orm::generated_field_names_contain(
                                #struct_name::__GOM_EXPOSED_RELATION_FIELDS,
                                #graphql_name,
                            ),
                            #unexposed,
                        );
                    };
                });
            }
            let search_weight = search_weight_tokens(&search_relation.weight, field.span())?;
            let search_fields = search_relation
                .fields
                .iter()
                .map(|field| syn::LitStr::new(field, field_name.span()))
                .collect::<Vec<_>>();
            let max_items = search_relation.max_items;
            let policy = option_lit_tokens(search_relation.policy.as_deref(), field.span());
            let search_target = relation_target_ident(&target_type, target_span)?;
            // The relation field's read decision is asked with its
            // declared key or `None`, as its resolver asks it.
            let relation_read_key =
                option_lit_tokens(field_meta.read_policy.as_deref(), field.span());
            let relation_read_source = quote! {
                sources.push(::graphql_orm::graphql::orm::SearchSourcePolicy::Field {
                    entity_name: #entity_name_lit,
                    field_name: #graphql_name,
                    policy_key: #relation_read_key,
                });
            };
            let relation_search_source = search_relation.policy.as_deref().map(|key| {
                quote! {
                    sources.push(::graphql_orm::graphql::orm::SearchSourcePolicy::Field {
                        entity_name: #entity_name_lit,
                        field_name: #graphql_name,
                        policy_key: ::core::option::Option::Some(#key),
                    });
                }
            });
            // The target is another derive's output: check each copied
            // field against its persisted names and search eligibility.
            for search_field in &search_fields {
                let message = format!(
                    "search_relation field `{}` is not a persisted field of `{}`",
                    search_field.value(),
                    target_type,
                );
                let unreadable = format!(
                    "search_relation field `{}` of `{}` is not GraphQL-readable; remove it from fields, make it readable, or add #[graphql_orm(allow_search_document)] to the target field",
                    search_field.value(),
                    target_type,
                );
                search_relation_field_checks.push(::quote::quote_spanned! {search_field.span()=>
                    const _: () = {
                        ::std::assert!(
                            ::graphql_orm::graphql::orm::generated_field_names_contain(
                                #search_target::__GOM_PERSISTED_FIELD_NAMES,
                                #search_field,
                            ),
                            #message,
                        );
                        ::std::assert!(
                            ::graphql_orm::graphql::orm::generated_field_names_contain(
                                #search_target::__GOM_SEARCH_DOCUMENT_FIELD_NAMES,
                                #search_field,
                            ),
                            #unreadable,
                        );
                    };
                });
            }
            search_relation_traversal_checks.push(quote! {
                        ::graphql_orm::graphql::orm::authorize_relation_target::<#search_target>(ctx, #is_multiple)?;
                    });
            if !schema_only {
                let mut key_bindings = Vec::new();
                for (index, source_col) in source_columns.iter().enumerate() {
                    let source_field = parsed_fields
                        .iter()
                        .find(|parsed| {
                            parsed
                                .field
                                .ident
                                .as_ref()
                                .is_some_and(|ident| ident == source_col)
                        })
                        .expect("relation source column validated above");
                    let src_ident = source_field
                        .field
                        .ident
                        .as_ref()
                        .expect("named struct field");
                    let arg_ident = quote::format_ident!("__gom_rel_key_{index}");
                    let value_expr = projection_lookup_sql_value(source_field, &arg_ident);
                    if is_option_type(&source_field.field.ty) {
                        key_bindings.push(quote! {
                                    if let ::core::option::Option::Some(#arg_ident) = __gom_hit.#src_ident.as_ref() {
                                        __gom_source_values.push(#value_expr);
                                    } else {
                                        __gom_skip_relation = true;
                                    }
                                });
                    } else {
                        key_bindings.push(quote! {
                            let #arg_ident = &__gom_hit.#src_ident;
                            __gom_source_values.push(#value_expr);
                        });
                    }
                }
                search_relation_hit_checks.push(quote! {
                            {
                                let mut __gom_batch_values = ::std::vec::Vec::with_capacity(hits.len());
                                for __gom_hit in hits {
                                    #[allow(unused_mut)]
                                    let mut __gom_skip_relation = false;
                                    let mut __gom_source_values = ::std::vec::Vec::new();
                                    #(#key_bindings)*
                                    if __gom_skip_relation {
                                        __gom_batch_values.push(::core::option::Option::None);
                                    } else {
                                        __gom_batch_values.push(::core::option::Option::Some(__gom_source_values));
                                    }
                                }
                                ::graphql_orm::graphql::orm::authorize_search_relation_target_rows_batch::<
                                    #search_target,
                                    #backend_marker,
                                >(
                                    typed_db,
                                    ctx,
                                    auth,
                                    &[#(#target_columns_tokens),*],
                                    &__gom_batch_values,
                                    &[#(#search_fields),*],
                                    &mut __gom_allowed_hits,
                                )
                                .await?;
                            }
                        });
            }
            search_relation_policy_tokens.push(quote! {
                        #relation_read_source
                        #relation_search_source
                        sources.push(::graphql_orm::graphql::orm::SearchSourcePolicy::Entity {
                            entity_name: <#search_target as ::graphql_orm::graphql::orm::Entity>::entity_name(),
                            read_policy: <#search_target as ::graphql_orm::graphql::orm::Entity>::metadata().read_policy,
                        });
                        for rust_name in [#(#search_fields),*] {
                            match <#search_target as ::graphql_orm::graphql::orm::Entity>::repository_field_policies()
                                .iter()
                                .find(|field| field.rust_name == rust_name)
                            {
                                ::core::option::Option::Some(field) => sources.push(::graphql_orm::graphql::orm::SearchSourcePolicy::Field {
                                    entity_name: <#search_target as ::graphql_orm::graphql::orm::Entity>::entity_name(),
                                    field_name: field.api_name,
                                    policy_key: field.read_policy,
                                }),
                                ::core::option::Option::None => sources.push(::graphql_orm::graphql::orm::SearchSourcePolicy::Unresolved),
                            }
                        }
                    });
            search_relation_defs.push(quote! {
                ::graphql_orm::graphql::orm::SearchRelationFieldDef {
                    relation_field: #graphql_name,
                    target_type: #target_type,
                    fields: &[#(#search_fields),*],
                    weight: #search_weight,
                    max_items: #max_items,
                    policy: #policy,
                }
            });
            quote! {
                ::core::option::Option::Some(::graphql_orm::graphql::orm::SearchRelationFieldDef {
                    relation_field: #graphql_name,
                    target_type: #target_type,
                    fields: &[#(#search_fields),*],
                    weight: #search_weight,
                    max_items: #max_items,
                    policy: #policy,
                })
            }
        } else {
            quote! { ::core::option::Option::None }
        };

        // Sibling derives are erased by rustc. Only the relation derive's
        // concrete output witness can prove an implementation skip is safe.
        let delegated_readable = scalar_output_is_readable(field, field_meta, false, &input.attrs)
            && (schema_only || legacy_graphql_complex);
        let generated_readable = field_meta.read_policy.is_none()
            && relation_generated_output_is_statically_readable(
                field,
                field_meta,
                &input.attrs,
                false,
            );
        let has_source_condition = field_meta.relation_source_condition.is_some();
        let has_target_condition = field_meta.relation_target_condition.is_some();
        let key_visibility = relation_key_visibility_tokens(&key_disclosures);
        relation_metadata_defs.push(quote! {
                    ::graphql_orm::graphql::orm::RelationMetadata {
                        has_source_condition: #has_source_condition,
                        has_target_condition: #has_target_condition,
                        key_visibility: #key_visibility,
                        is_readable: #delegated_readable || (#generated_readable && _generated_output.contains(&#graphql_name)),
                        field_name: #graphql_name,
                        target_type: #target_type,
                        source_column: #source_column,
                        target_column: #target_column,
                        source_columns: &[#(#source_columns_tokens),*],
                        target_columns: &[#(#target_columns_tokens),*],
                        is_multiple: #is_multiple,
                        emit_foreign_key: #emit_foreign_key,
                        on_delete: #on_delete,
                        propagate_change: #propagate_change,
                        search_fields: #search_fields_tokens,
                    }
                });

        if field_meta.relation_filter {
            if !is_multiple
                || !field_meta.graphql_readable()
                || field_meta.read_policy.is_some()
                || field_meta.relation_source_condition.is_some()
                || field_meta.relation_target_condition.is_some()
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "relation(filter) requires an unconditional public collection without a field policy",
                ));
            }
            let target = relation_target_ident(&target_type, target_span)?;
            let target_where = quote::format_ident!("{}WhereInput", target);
            let source_physical = source_columns
                .iter()
                .map(|name| {
                    let source = parsed_fields
                        .iter()
                        .find(|p| p.field.ident.as_ref().is_some_and(|i| i == name))
                        .ok_or_else(|| {
                            syn::Error::new_spanned(
                                field,
                                format!(
                                    "Relation '{}' references unknown source field '{}' on '{}'",
                                    rust_name, name, struct_name
                                ),
                            )
                        })?;
                    Ok(source.meta.db_column.as_deref().unwrap_or(name).to_owned())
                })
                .collect::<syn::Result<Vec<_>>>()?;
            where_input_fields.push(quote! {
                /// Match any authorized related row satisfying one of these alternatives; an empty list matches nothing.
                #[graphql(name = #graphql_name)]
                pub #field_name: ::core::option::Option<::std::vec::Vec<#target_where>>,
            });
            repo_only_filter_identity_checks.push(quote! {
                if let ::core::option::Option::Some(ref alts) = self.#field_name {
                    for (idx, alt) in alts.iter().enumerate() {
                        ::graphql_orm::graphql::orm::DatabaseFilter::__gom_append_repo_filter_shape(
                            alt,
                            &::std::format!("{prefix}{}[{idx}].", #rust_name),
                            __gom_repo_parts,
                        );
                    }
                }
            });
            filter_is_empty_checks.push(quote! { if self.#field_name.is_some() { return false; } });
            related_present.push(quote! { self.#field_name.is_some() });
            related_clock_checks.push(quote! {
                        self.#field_name.as_ref().is_some_and(|alts| {
                            alts.iter().any(::graphql_orm::graphql::orm::DatabaseFilter::requires_policy_clock)
                        })
                    });
            related_derived_checks.push(quote! {
                        self.#field_name.as_ref().is_some_and(|alts| {
                            alts.iter().any(::graphql_orm::graphql::orm::DatabaseFilter::has_derived_filters)
                        })
                    });
            related_clock_find.push(quote! {
                if let ::core::option::Option::Some(ref alts) = self.#field_name {
                    for alt in alts {
                        if let ::core::option::Option::Some(clock) =
                            ::graphql_orm::graphql::orm::DatabaseFilter::policy_clock(alt)
                        {
                            return ::core::option::Option::Some(clock);
                        }
                    }
                }
            });
            closure_stability_checks.push(quote! {
                        (self.#field_name.is_none()
                            || self.__gom_related.get(#graphql_name).is_some_and(|(clauses, _)| {
                                !clauses.is_empty()
                                    && clauses
                                        .iter()
                                        .all(::graphql_orm::graphql::orm::RowBoundSql::is_stable_relation_clause)
                            }))
                    });
            related_validate.push(quote! {
                        if self.#field_name.is_some() && !self.__gom_related.contains_key(#graphql_name) {
                            return ::core::result::Result::Err(::graphql_orm::sqlx::Error::Protocol("relation filter requires request authorization".into()));
                        }
                    });
            related_render.push(quote! {
                        if self.#field_name.is_some() {
                            if let ::core::option::Option::Some((default_clauses, default_binds)) = self.__gom_related.get(#graphql_name) {
                                let (rendered_clauses, rendered_binds);
                                let (clauses, binds) = if let (
                                    ::core::option::Option::Some(clock),
                                    ::core::option::Option::Some(clock_renderer),
                                ) = (_gom_clock, self.__gom_related_clock.get(#graphql_name))
                                {
                                    let rendered = clock_renderer.render(clock);
                                    rendered_clauses = rendered.0;
                                    rendered_binds = rendered.1;
                                    (&rendered_clauses, &rendered_binds)
                                } else {
                                    (default_clauses, default_binds)
                                };
                                // The source keys refer to the governed
                                // row as a value: bind it to the requested
                                // row, or to this entity's table at the
                                // root of a statement (#796).
                                let row = match _gom_table {
                                    ::core::option::Option::Some(row) => ::std::borrow::Cow::Borrowed(row),
                                    ::core::option::Option::None => ::std::borrow::Cow::Owned(
                                        <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT
                                            .render_table_identifier_path(
                                                <#struct_name as ::graphql_orm::graphql::orm::DatabaseEntity>::TABLE_NAME,
                                            ),
                                    ),
                                };
                                conditions.extend(clauses.iter().map(|clause| clause.bind(&row)));
                                values.extend(binds.iter().cloned());
                            }
                        }
                    });
            related_prepare.push(quote! {
                        if let ::core::option::Option::Some(alternatives) = self.#field_name.as_mut() {
                            ::graphql_orm::graphql::orm::__ensure_entity_rls_request_context::<#target, #backend_marker>(
                                ctx,
                                <#target as ::graphql_orm::graphql::orm::Entity>::entity_name(),
                            )?;
                            ::graphql_orm::db::request_entity_database::<#struct_name, #backend_marker>(ctx)?
                                .ensure_readable_field(ctx, <#struct_name as ::graphql_orm::graphql::orm::Entity>::entity_name(), #graphql_name, ::core::option::Option::None, ::core::option::Option::None).await
                                .map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
                            for filter in alternatives.iter_mut() {
                                filter.__gom_prepare_read(ctx, depth + 1, budget).await?;
                            }
                            let predicate = ::graphql_orm::graphql::orm::prepare_static_relation_filter::<
                                #backend_marker, #struct_name, #target, #target_where
                            >(ctx, #graphql_name, #unraw_rust_name, &[#((#source_physical, #target_columns)),*], alternatives, budget).await?;
                            let (default_predicate, clock_renderer) = predicate.into_parts();
                            self.__gom_related.insert(#graphql_name.to_owned(), default_predicate);
                            if let ::core::option::Option::Some(renderer) = clock_renderer {
                                self.__gom_related_clock.insert(#graphql_name.to_owned(), renderer);
                            }
                        }
                    });
        }

        if let Some(order_aggregate) = &field_meta.relation_order_aggregate {
            if field_meta.relation_source_condition.is_some()
                || field_meta.relation_target_condition.is_some()
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "relation order_aggregate is not supported on conditional relations",
                ));
            }
            if !field_meta.graphql_readable() {
                return Err(syn::Error::new_spanned(
                    field,
                    "relation order_aggregate requires a readable public relation",
                ));
            }
            // A field read policy is decided per parent record, but an
            // ORDER BY term ranks every parent in one SQL statement, so
            // the policy cannot be enforced on the count. Refuse rather
            // than order by counts the caller may not be allowed to read.
            if field_meta.read_policy.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "relation order_aggregate cannot be combined with a relation read_policy; per-record field policies cannot be enforced on an ORDER BY count",
                ));
            }
            debug_assert_eq!(order_aggregate.aggregate, "count");
            if !order_by_graphql_names.insert(order_aggregate.name.clone()) {
                return Err(syn::Error::new(
                    order_aggregate.name_span,
                    format!(
                        "duplicate generated ordering field `{}`",
                        order_aggregate.name
                    ),
                ));
            }
            let aggregate_name = &order_aggregate.name;
            let order_field_name =
                rust_ident_from_graphql_name(aggregate_name, order_aggregate.name_span)?;
            if !order_by_rust_names.insert(order_field_name.to_string()) {
                return Err(syn::Error::new(
                    order_aggregate.name_span,
                    format!(
                        "ordering field `{aggregate_name}` conflicts with another generated Rust order-input field"
                    ),
                ));
            }
            let target_type = relation_target_ident(&target_type, target_span)?;
            let dialect = backend_dialect_tokens(backend);
            // `(target column, source column)` pairs as generated
            // SQL renders them. The count joins them through an
            // alias allocated at run time (#796).
            let count_keys = source_columns
                .iter()
                .zip(target_columns.iter())
                .map(|(source_column, target_column)| {
                    let source = parsed_fields
                        .iter()
                        .find(|parsed| {
                            parsed
                                .field
                                .ident
                                .as_ref()
                                .is_some_and(|ident| ident == source_column)
                        })
                        .expect("relation source columns were validated above");
                    let source_physical = source.meta.db_column.as_deref().unwrap_or(source_column);
                    let target_key = backend_render_identifier_path(backend, target_column);
                    let source_key = backend_render_identifier_path(backend, source_physical);
                    quote! { (#target_key, #source_key) }
                })
                .collect::<Vec<_>>();
            // Unprepared inputs render a count that matches no rows and
            // fail `validate_order`, so no builder executes them.
            let unauthorized_format = "(SELECT COUNT(*) FROM {} WHERE 1 = 0) {}";
            relation_order_match_arms.push(quote! {
                        if let ::core::option::Option::Some(dir) = &self.#order_field_name {
                            match self.__gom_relation_counts.get(#aggregate_name) {
                                ::core::option::Option::Some((expression, _)) => parts.push(::std::format!("{} {}", expression, dir.to_sql())),
                                ::core::option::Option::None => parts.push(::std::format!(
                                    #unauthorized_format,
                                    #dialect.render_identifier_path(
                                        <#target_type as ::graphql_orm::graphql::orm::DatabaseEntity>::TABLE_NAME,
                                    ),
                                    dir.to_sql(),
                                )),
                            }
                        }
                    });
            relation_order_value_arms.push(quote! {
                        if self.#order_field_name.is_some() {
                            if let ::core::option::Option::Some((_, binds)) = self.__gom_relation_counts.get(#aggregate_name) {
                                values.extend(binds.iter().cloned());
                            }
                        }
                    });
            relation_order_validate.push(quote! {
                        if self.#order_field_name.is_some() && !self.__gom_relation_counts.contains_key(#aggregate_name) {
                            return ::core::result::Result::Err(::graphql_orm::sqlx::Error::Protocol(
                                "relation count ordering requires request authorization".into(),
                            ));
                        }
                    });
            relation_order_present.push(quote! { self.#order_field_name.is_some() });
            relation_order_prepare.push(quote! {
                        if self.#order_field_name.is_some() {
                            // The count reads the target table: an RLS target
                            // needs request database authorization.
                            ::graphql_orm::graphql::orm::__ensure_entity_rls_request_context::<#target_type, #backend_marker>(
                                ctx,
                                <#target_type as ::graphql_orm::graphql::orm::Entity>::entity_name(),
                            )?;
                            ::graphql_orm::db::request_entity_database::<#struct_name, #backend_marker>(ctx)?
                                .ensure_readable_field(ctx, <#struct_name as ::graphql_orm::graphql::orm::Entity>::entity_name(), #graphql_name, ::core::option::Option::None, ::core::option::Option::None).await
                                .map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
                            let prepared = ::graphql_orm::graphql::orm::prepare_relation_count_order::<
                                #backend_marker, #struct_name, #target_type
                            >(
                                ctx,
                                #graphql_name,
                                #unraw_rust_name,
                                #is_multiple,
                                <#struct_name as ::graphql_orm::graphql::orm::DatabaseEntity>::TABLE_NAME,
                                &[#(#count_keys),*],
                                budget,
                            ).await?;
                            self.__gom_relation_counts.insert(#aggregate_name.to_owned(), prepared);
                        }
                    });
            *public_order_by_field_count += 1;
            order_by_fields.push(quote! {
                        #[graphql(name = #aggregate_name)]
                        pub #order_field_name: ::core::option::Option<::graphql_orm::graphql::orm::OrderDirection>,
                    });
        }
    }

    // Initialize relation fields to empty
    if is_vec_type(field_type) {
        from_row_fields.push(quote! { #field_name: ::std::vec::Vec::new(), });
    } else if is_option_type(field_type) {
        from_row_fields.push(quote! { #field_name: ::core::option::Option::None, });
    } else {
        from_row_fields.push(quote! { #field_name: Default::default(), });
    }

    Ok(())
}
