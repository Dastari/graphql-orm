use super::codegen::{EntityCodegenAccum, EntityCodegenContext};
use super::codegen_relations::collect_relation_or_skipped_field;
use super::entity_attrs::{
    RECORD_VERSION_FIELD, bounded_generated_identifier, has_repository_entity_attribute,
    sanitize_generated_identifier_part,
};
use super::filters::generate_filter_field;
use super::helpers::{
    backup_policy_tokens, backup_value_kind_tokens, lifetime_tokens, order_field_variant,
    rust_ident_from_graphql_name, search_weight_tokens, semantic_classification_rank,
    semantic_classification_tokens, spatial_geometry_type_tokens,
};
use super::metadata::{FieldMetadata, ParsedField};
use super::policy_rls::option_lit_tokens;
use super::row_decode::generate_row_field_assignment;
use super::sql_types::{
    MSSQL_INDEXABLE_STRING, decimal_default_sql, decimal_definition_tokens, is_byte_vec_type,
    is_mssql_string_type, is_option_type, is_plain_string_type, is_serde_json_value_or_option,
    is_string_type, native_timestamp_column, option_inner_type, rust_type_to_sql_type,
    type_path_last_ident,
};
use super::visibility::{
    graphql_output_is_statically_readable, relation_column_identity, scalar_output_is_readable,
};
use crate::backend::{
    BackendKind, backend_current_epoch_expr, backend_current_offset_datetime_expr,
    backend_current_timestamp_expr, backend_quote_identifier_path, backend_render_identifier_path,
};
use crate::naming::graphql_field_name;
use crate::{Case, Casing};
use quote::quote;
use syn::spanned::Spanned;

pub(super) fn collect_entity_fields(
    ctx: &EntityCodegenContext<'_>,
    parsed_fields: &[ParsedField],
    accum: &mut EntityCodegenAccum,
) -> syn::Result<()> {
    let input = ctx.input;
    let graphql_rename_fields = ctx.entity_meta.graphql_rename_fields.as_deref();
    let serde_rename_all = ctx.entity_meta.serde_rename_all.as_deref();

    for parsed_field in parsed_fields {
        let declared_field_names = &mut accum.declared_field_names;
        let subscription_field_policy_arms = &mut accum.subscription_field_policy_arms;
        let managed_version_api_name = &mut accum.managed_version_api_name;
        let field = &parsed_field.field;
        let field_name = field
            .ident
            .as_ref()
            .ok_or_else(|| syn::Error::new_spanned(field, "GraphQLEntity requires named fields"))?;
        let field_type = &field.ty;
        let field_meta = parsed_field.meta.clone();

        if field_meta.search_relation.is_some() && !field_meta.is_relation {
            return Err(syn::Error::new(
                field.span(),
                "graphql_orm(search_relation(...)) requires a #[relation(...)] field",
            ));
        }
        if field_meta.search.is_some() && (field_meta.is_relation || field_meta.skip_db) {
            return Err(syn::Error::new(
                field.span(),
                "graphql_orm(searchable(...)) requires a persisted scalar field",
            ));
        }
        if !field_meta.search_json.is_empty() && (field_meta.is_relation || field_meta.skip_db) {
            return Err(syn::Error::new(
                field.span(),
                "graphql_orm(search_json(...)) requires a persisted JSON field",
            ));
        }
        if field_meta.allow_search_document && (field_meta.is_relation || field_meta.skip_db) {
            return Err(syn::Error::new(
                field.span(),
                "graphql_orm(allow_search_document) requires a persisted field",
            ));
        }

        let subscription_api_name = graphql_field_name(
            &field_meta,
            &field_name.to_string(),
            graphql_rename_fields,
            serde_rename_all,
        );
        declared_field_names.push(subscription_api_name.clone());
        let subscription_allowed = !has_repository_entity_attribute(&input.attrs)
            && field_meta.graphql_readable()
            && (!field_meta.graphql_skip || field_meta.is_relation)
            && field_meta.subscribe
            && !field_meta.subscription_custom_resolver;
        let subscription_read_policy = field_meta
            .read_policy
            .as_ref()
            .map(|policy| quote! { ::core::option::Option::Some(#policy) })
            .unwrap_or_else(|| quote! { ::core::option::Option::None });
        subscription_field_policy_arms.push(quote! {
            #subscription_api_name => ::core::option::Option::Some((#subscription_api_name, #subscription_allowed, #subscription_read_policy)),
        });
        if subscription_api_name == RECORD_VERSION_FIELD
            && parsed_fields
                .iter()
                .any(|parsed| parsed.meta.managed_version)
        {
            return Err(syn::Error::new(
                field.span(),
                "this entity has a managed record version, which is also served as the generated `RecordVersion` field; rename this field",
            ));
        }
        if field_meta.managed_version
            && field_meta.graphql_readable()
            && !field_meta.graphql_skip
            && !has_repository_entity_attribute(&input.attrs)
        {
            *managed_version_api_name = Some(subscription_api_name.clone());
            subscription_field_policy_arms.push(quote! {
                #RECORD_VERSION_FIELD => ::core::option::Option::Some((#subscription_api_name, #subscription_allowed, #subscription_read_policy)),
            });
        }

        // Skip relation fields for column list
        if field_meta.is_relation || field_meta.skip_db {
            collect_relation_or_skipped_field(
                ctx,
                parsed_fields,
                field,
                field_name,
                field_type,
                &field_meta,
                accum,
            )?;
            continue;
        }

        collect_persisted_field(
            ctx,
            parsed_fields,
            field,
            field_name,
            field_type,
            field_meta,
            accum,
        )?;
    }

    Ok(())
}

fn collect_persisted_field(
    ctx: &EntityCodegenContext<'_>,
    parsed_fields: &[ParsedField],
    field: &syn::Field,
    field_name: &syn::Ident,
    field_type: &syn::Type,
    field_meta: FieldMetadata,
    accum: &mut EntityCodegenAccum,
) -> syn::Result<()> {
    let input = ctx.input;
    let identity_only = ctx.identity_only;
    let struct_name = ctx.struct_name;
    let entity_meta = &ctx.entity_meta;
    let backend = ctx.backend;
    let backend_marker = &ctx.backend_marker;
    let entity_name_lit = &ctx.entity_name_lit;
    let graphql_rename_fields = ctx.entity_meta.graphql_rename_fields.as_deref();
    let serde_rename_all = ctx.entity_meta.serde_rename_all.as_deref();
    let entity_classification = ctx.entity_classification.as_str();
    let legacy_graphql_complex = ctx.legacy_graphql_complex;
    let owns_graphql_output = ctx.owns_graphql_output;
    let raw_table_name = ctx.raw_table_name.as_str();
    let sql_table = &ctx.sql_table;
    let plain_object = ctx.plain_object;
    let aggregate_field_name = &ctx.aggregate_field_name;
    let mssql_key_fields = &ctx.mssql_key_fields;

    let EntityCodegenAccum {
        object_field_names,
        index_defs,
        column_names,
        search_column_names,
        search_base_columns,
        projected_column_names,
        mssql_parameter_types,
        column_defs,
        constraint_defs,
        primary_key_cols,
        primary_key_declarations,
        persisted_columns,
        where_input_fields,
        order_by_fields,
        public_order_by_field_count,
        repo_only_filter_identity_checks,
        filter_to_sql,
        filter_to_entity_match,
        filter_is_empty_checks,
        closure_stability_checks,
        filter_contains_spatial_checks,
        filter_validation_checks,
        filter_referenced_field_checks,
        from_row_fields,
        search_field_defs,
        search_json_path_defs,
        search_document_chunks,
        sortable_columns,
        order_referenced_field_checks,
        order_by_graphql_names,
        order_by_rust_names,
        object_field_methods,
        scalar_object_fields,
        identity_field_methods,
        identity_field_names,
        managed_version_api_name,
        repository_field_policy_defs,
        sensitive_json_keys,
        persisted_field_rust_names,
        search_document_field_names,
        semantic_field_defs,
        semantic_record_version,
        semantic_lifetime,
        aggregate_field_variants,
        aggregate_field_match_arms,
        aggregate_text_check_arms,
        sort_key_columns,
        sort_key_binds,
        sort_key_const_asserts,
        sort_key_pk_binds,
        ..
    } = accum;

    let rust_name = field_name.to_string();
    let graphql_name = graphql_field_name(
        &field_meta,
        &rust_name,
        graphql_rename_fields,
        serde_rename_all,
    );
    if field_meta.graphql_readable() {
        let description = field_meta
            .description
            .as_deref()
            // Field metadata supplies a description or a generated fallback.
            .expect("field descriptions are resolved during parsing");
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
        let classification_tokens = semantic_classification_tokens(classification, field.span())?;
        let export_tokens = if field_meta.non_exportable || classification == "secret" {
            quote! { ::graphql_orm::graphql::orm::GraphqlSemanticExport::NeverExport }
        } else {
            quote! { ::graphql_orm::graphql::orm::GraphqlSemanticExport::Exportable }
        };
        let type_name = type_path_last_ident(option_inner_type(field_type).unwrap_or(field_type))
            .map(ToString::to_string)
            .unwrap_or_default();
        let is_numeric = matches!(
            type_name.as_str(),
            "i8" | "i16"
                | "i32"
                | "i64"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "usize"
                | "f32"
                | "f64"
                | "Decimal"
        );
        let is_float = matches!(type_name.as_str(), "f32" | "f64");
        let is_decimal = type_name == "Decimal";
        let filter_input = if field_meta.filter_exposure().is_public() {
            match field_meta.filterable.as_deref() {
                Some(_) if field_meta.enum_text => {
                    let filter = super::enum_text::filter_type(field_type);
                    quote! { ::core::option::Option::Some(#filter::graphql_semantic_filter_input()) }
                }
                Some(kind) => {
                    let helper = match kind {
                        "string" => "StringFilter",
                        "uuid" => "UuidFilter",
                        "number" => "IntFilter",
                        "int64" => "Int64Filter",
                        "decimal" => "DecimalFilter",
                        "boolean" | "bool" => "BoolFilter",
                        "bytes" => "BytesFilter",
                        "date" => "DateFilter",
                        "spatial" => "SpatialFilter",
                        _ => {
                            return Err(syn::Error::new_spanned(
                                field,
                                "unsupported canonical filter type",
                            ));
                        }
                    };
                    let helper = syn::Ident::new(helper, field.span());
                    quote! { ::core::option::Option::Some(::graphql_orm::graphql::filters::#helper::graphql_semantic_filter_input()) }
                }
                None => quote! { ::core::option::Option::None },
            }
        } else {
            quote! { ::core::option::Option::None }
        };
        let groupable = !field_meta.is_json_field
            && field_meta.spatial.is_none()
            && !is_byte_vec_type(field_type);
        let is_boolean = type_name == "bool" || field_meta.is_boolean_field;
        let aggregate_operators = if is_numeric {
            quote! { ::std::vec![
                ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Count,
                ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Min,
                ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Max,
                ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Sum,
            ] }
        } else if groupable && !is_boolean && !field_meta.enum_text {
            quote! { ::std::vec![
                ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Count,
                ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Min,
                ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Max,
            ] }
        } else {
            quote! { ::std::vec![::graphql_orm::graphql::orm::GraphqlAggregateOperator::Count] }
        };
        let aggregate_value_kind = if is_numeric {
            if is_float {
                quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlAggregateValueKind::Floating) }
            } else if is_decimal {
                quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlAggregateValueKind::Decimal) }
            } else {
                quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlAggregateValueKind::Integral) }
            }
        } else if groupable && !is_boolean && !field_meta.enum_text {
            quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlAggregateValueKind::Text) }
        } else {
            quote! { ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlAggregateValueKind::Count) }
        };
        let has_field_policy = field_meta.read_policy.is_some();
        let sortable = field_meta.order_exposure().is_public();
        if let Some(lifetime) = entity_meta
            .lifetime
            .as_ref()
            .filter(|lifetime| lifetime.field == rust_name)
        {
            *semantic_lifetime = Some(lifetime_tokens(
                lifetime,
                field,
                &field_meta,
                &graphql_name,
                &type_name,
                classification,
            )?);
        }
        if field_meta.is_version {
            let mode = if field_meta.managed_version {
                quote! { ::graphql_orm::graphql::orm::GraphqlRecordVersionMode::Managed }
            } else {
                quote! { ::graphql_orm::graphql::orm::GraphqlRecordVersionMode::Cas }
            };
            *semantic_record_version = quote! {
                ::core::option::Option::Some(::graphql_orm::graphql::orm::GraphqlRecordVersionMetadata {
                    field: ::std::string::ToString::to_string(#graphql_name),
                    mode: #mode,
                })
            };
        }
        let type_ref = if field_meta.enum_text {
            quote! {
                ::graphql_orm::graphql::orm::__parse_graphql_enum_type(
                    &<#field_type as ::graphql_orm::async_graphql::OutputType>::qualified_type_name(),
                ).expect("macro-generated public GraphQL field type must be valid")
            }
        } else {
            quote! {
                ::graphql_orm::graphql::orm::parse_graphql_type(
                    &<#field_type as ::graphql_orm::async_graphql::OutputType>::qualified_type_name(),
                ).expect("macro-generated public GraphQL field type must be valid")
            }
        };
        semantic_field_defs.push(quote! {
            ::graphql_orm::graphql::orm::__gom_semantic_field(
            ::graphql_orm::graphql::orm::GraphqlSemanticFieldMetadata {
                field_name: ::std::string::ToString::to_string(#graphql_name),
                description: ::std::string::ToString::to_string(#description),
                type_ref: #type_ref,
                selectable: true,
                filter_operators: ::std::vec::Vec::new(),
                filter_input: #filter_input,
                sortable: #sortable,
                groupable: #groupable,
                aggregate_operators: #aggregate_operators,
                aggregate_value_kind: #aggregate_value_kind,
                relationship: ::core::option::Option::None,
                classification: #classification_tokens,
                export: #export_tokens,
                has_field_policy: #has_field_policy,
            })
        });
    }
    if !field_meta.is_relation && !field_meta.skip_db {
        let read_policy = field_meta
            .read_policy
            .as_deref()
            .map(|policy| quote! { ::core::option::Option::Some(#policy) })
            .unwrap_or_else(|| quote! { ::core::option::Option::None });
        let write_policy = field_meta
            .write_policy
            .as_deref()
            .map(|policy| quote! { ::core::option::Option::Some(#policy) })
            .unwrap_or_else(|| quote! { ::core::option::Option::None });
        let sensitive = field_meta.sensitive
            || parsed_fields.iter().any(|f| {
                f.meta
                    .relation_hidden_source_keys
                    .iter()
                    .any(|pair| pair.from == rust_name)
            });
        if sensitive {
            if let Some(span) = field_meta.serde_flatten {
                return Err(syn::Error::new(
                    span,
                    "#[serde(flatten)] is not supported on #[graphql_orm(sensitive)] fields",
                ));
            }
            if let Some(span) = field_meta.serde_unsupported_rename {
                return Err(syn::Error::new(
                    span,
                    "unsupported #[serde(rename(...))] option on #[graphql_orm(sensitive)] field; expected serialize or deserialize",
                ));
            }
            if let Some(span) = entity_meta.serde_unsupported_rename_all {
                return Err(syn::Error::new(
                    span,
                    "unsupported #[serde(rename_all(...))] option on an entity with #[graphql_orm(sensitive)] fields; expected serialize or deserialize",
                ));
            }
            sensitive_json_keys.insert(rust_name.clone());
            sensitive_json_keys.insert(graphql_name.clone());
            if let Some(column) = field_meta.db_column.as_deref() {
                sensitive_json_keys.insert(column.to_string());
            }
            if let Some(serde_serialize_name) = field_meta.serde_serialize_name.as_deref() {
                sensitive_json_keys.insert(serde_serialize_name.to_string());
            } else if let Some(serde_name) = field_meta.serde_name.as_deref() {
                sensitive_json_keys.insert(serde_name.to_string());
            } else if let Some((rule, span)) = entity_meta
                .serde_serialize_rename_all
                .as_deref()
                .zip(entity_meta.serde_serialize_rename_all_span)
                .or_else(|| {
                    entity_meta
                        .serde_rename_all
                        .as_deref()
                        .zip(entity_meta.serde_rename_all_span)
                })
            {
                let renamed = crate::naming::serde_apply_rename_rule(&rust_name, rule)
                        .ok_or_else(|| {
                            syn::Error::new(
                                span,
                                format!(
                                    "unsupported #[serde(rename_all)] rule `{rule}` on an entity with #[graphql_orm(sensitive)] fields"
                                ),
                            )
                        })?;
                sensitive_json_keys.insert(renamed);
            }
        }
        persisted_field_rust_names.push(rust_name.clone());
        if graphql_output_is_statically_readable(
            field,
            &field_meta,
            owns_graphql_output,
            &input.attrs,
            true,
        ) || field_meta.allow_search_document
        {
            search_document_field_names.push(rust_name.clone());
        }
        repository_field_policy_defs.push(quote! {
            ::graphql_orm::graphql::orm::RepositoryFieldPolicyDef {
                rust_name: #rust_name,
                api_name: #graphql_name,
                read_policy: #read_policy,
                write_policy: #write_policy,
                sensitive: #sensitive,
            }
        });
        if field_meta.graphql_readable() {
            let variant_name = rust_name.to_case(Case::Pascal);
            let mut variant = syn::parse_str::<syn::Ident>(&variant_name).map_err(|_| {
                syn::Error::new_spanned(
                    field_name,
                    "aggregate field cannot form a Rust enum variant",
                )
            })?;
            variant.set_span(field.span());
            let column_name = field_meta
                .db_column
                .as_deref()
                .unwrap_or(rust_name.as_str());
            let scalar_type = option_inner_type(field_type).unwrap_or(field_type);
            let aggregate_nullable = is_option_type(field_type);
            let type_name = type_path_last_ident(scalar_type)
                .map(ToString::to_string)
                .unwrap_or_default();
            let kind = if field_meta.decimal.is_some() {
                let definition = decimal_definition_tokens(&field_meta);
                quote! {
                    ::graphql_orm::graphql::orm::AggregateFieldKind::Decimal(
                        #definition
                    )
                }
            } else if matches!(
                type_name.as_str(),
                "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
            ) {
                quote! { ::graphql_orm::graphql::orm::AggregateFieldKind::Integral }
            } else if matches!(type_name.as_str(), "f32" | "f64") {
                quote! { ::graphql_orm::graphql::orm::AggregateFieldKind::Floating }
            } else if type_name == "bool" || field_meta.is_boolean_field {
                quote! { ::graphql_orm::graphql::orm::AggregateFieldKind::Boolean }
            } else {
                quote! { ::graphql_orm::graphql::orm::AggregateFieldKind::Text }
            };
            let groupable = !field_meta.is_json_field
                && field_meta.spatial.is_none()
                && !is_byte_vec_type(scalar_type);
            let operators = if field_meta.decimal.is_some()
                || matches!(
                    type_name.as_str(),
                    "i8" | "i16"
                        | "i32"
                        | "i64"
                        | "isize"
                        | "u8"
                        | "u16"
                        | "u32"
                        | "u64"
                        | "usize"
                        | "f32"
                        | "f64"
                ) {
                quote! { &[
                    ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Count,
                    ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Min,
                    ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Max,
                    ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Sum,
                ] }
            } else if groupable
                && type_name != "bool"
                && !field_meta.is_boolean_field
                && !field_meta.enum_text
            {
                quote! { &[
                    ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Count,
                    ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Min,
                    ::graphql_orm::graphql::orm::GraphqlAggregateOperator::Max,
                ] }
            } else {
                quote! { &[::graphql_orm::graphql::orm::GraphqlAggregateOperator::Count] }
            };
            if field_meta.enum_text {
                let enum_type = super::enum_text::enum_type(field_type);
                let entity = struct_name.to_string();
                aggregate_text_check_arms.push(quote! {
                    #rust_name => ::graphql_orm::graphql::orm::__enum_text_check::<#enum_type>(
                        text, #column_name, #entity, #rust_name,
                    )
                });
            }
            aggregate_field_variants.push(quote! { #variant });
            aggregate_field_match_arms.push(quote! {
                #aggregate_field_name::#variant => {
                    static FIELD: ::graphql_orm::graphql::orm::AggregateFieldRef =
                        ::graphql_orm::graphql::orm::AggregateFieldRef::generated(
                            #rust_name,
                            #graphql_name,
                            #column_name,
                            #kind,
                            #aggregate_nullable,
                            #groupable,
                            #operators,
                        );
                    &FIELD
                }
            });
        }
    }
    let db_col = field_meta
        .db_column
        .clone()
        .unwrap_or_else(|| rust_name.clone());
    let db_col_sql = backend_render_identifier_path(backend, &db_col);
    let db_col_identity = backend_quote_identifier_path(backend, &db_col);
    if entity_meta.default_sort.is_some() {
        persisted_columns.push(db_col.clone());
    }
    let column_part = crate::backend::identifier_path_parts(backend, &db_col_sql)
        .last()
        .unwrap_or(&db_col_sql);
    let qualified_db_col_sql = format!("{sql_table}.{column_part}");
    if entity_meta.rls.is_some() {
        search_base_columns.push(column_part.to_owned());
    }
    projected_column_names
        .insert(relation_column_identity(backend, &db_col, true).to_ascii_lowercase());
    let constraint_type = option_inner_type(field_type).unwrap_or(field_type);
    let constraint_type_name = quote! { #constraint_type }.to_string().replace(' ', "");
    let numeric_constraint_type = matches!(
        constraint_type_name.as_str(),
        "i8" | "i16"
            | "i32"
            | "i64"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "usize"
            | "f32"
            | "f64"
    );
    if (field_meta.non_negative
        || field_meta.minimum.is_some()
        || field_meta.maximum.is_some()
        || field_meta.exclusive_minimum.is_some()
        || field_meta.exclusive_maximum.is_some())
        && !numeric_constraint_type
    {
        return Err(syn::Error::new(
            field.span(),
            "numeric constraints require a numeric scalar field",
        ));
    }
    if (field_meta.min_length.is_some() || field_meta.max_length.is_some())
        && !is_string_type(constraint_type)
        && !is_byte_vec_type(constraint_type)
    {
        return Err(syn::Error::new(
            field.span(),
            "length constraints require String or Vec<u8>",
        ));
    }
    if !field_meta.one_of.is_empty() && !is_string_type(constraint_type) {
        return Err(syn::Error::new(
            field.span(),
            "one_of currently requires String or Option<String>",
        ));
    }
    if let (Some(minimum), Some(maximum)) = (&field_meta.minimum, &field_meta.maximum)
        && minimum
            .parse::<f64>()
            .ok()
            .zip(maximum.parse::<f64>().ok())
            .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(syn::Error::new(field.span(), "min must not exceed max"));
    }
    if field_meta.minimum.is_some() && field_meta.exclusive_minimum.is_some() {
        return Err(syn::Error::new(
            field.span(),
            "min and min_exclusive cannot both be declared",
        ));
    }
    if field_meta.maximum.is_some() && field_meta.exclusive_maximum.is_some() {
        return Err(syn::Error::new(
            field.span(),
            "max and max_exclusive cannot both be declared",
        ));
    }
    let lower = field_meta
        .minimum
        .as_ref()
        .map(|value| (value, false))
        .or_else(|| {
            field_meta
                .exclusive_minimum
                .as_ref()
                .map(|value| (value, true))
        });
    let upper = field_meta
        .maximum
        .as_ref()
        .map(|value| (value, false))
        .or_else(|| {
            field_meta
                .exclusive_maximum
                .as_ref()
                .map(|value| (value, true))
        });
    if let (Some((lower, lower_exclusive)), Some((upper, upper_exclusive))) = (lower, upper)
        && lower
            .parse::<f64>()
            .ok()
            .zip(upper.parse::<f64>().ok())
            .is_some_and(|(lower, upper)| {
                lower > upper || (lower == upper && (lower_exclusive || upper_exclusive))
            })
    {
        return Err(syn::Error::new(
            field.span(),
            "numeric lower bound must leave a non-empty range below the upper bound",
        ));
    }
    if field_meta
        .min_length
        .zip(field_meta.max_length)
        .is_some_and(|(minimum, maximum)| minimum > maximum)
    {
        return Err(syn::Error::new(
            field.span(),
            "min_length must not exceed max_length",
        ));
    }
    let constraint_prefix = format!(
        "graphql_orm_check_{}_{}",
        raw_table_name
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            })
            .collect::<String>(),
        db_col
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            })
            .collect::<String>(),
    );
    let mut push_constraint = |suffix: &str, expression: String| {
        let mut name = format!("{constraint_prefix}_{suffix}");
        if name.len() > 63 {
            let mut hash = 0xcbf29ce484222325u64;
            for byte in name.as_bytes() {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
            name = format!("{}_{}", &name[..46], format_args!("{hash:016x}"));
        }
        constraint_defs.push(quote! {
            ::graphql_orm::graphql::orm::CheckConstraintDef {
                name: #name,
                expression: #expression,
            }
        });
    };
    if field_meta.non_negative {
        push_constraint("non_negative", format!("{db_col_sql} >= 0"));
    }
    if let Some(minimum) = &field_meta.minimum {
        push_constraint("min", format!("{db_col_sql} >= {minimum}"));
    }
    if let Some(maximum) = &field_meta.maximum {
        push_constraint("max", format!("{db_col_sql} <= {maximum}"));
    }
    if let Some(minimum) = &field_meta.exclusive_minimum {
        push_constraint("min_exclusive", format!("{db_col_sql} > {minimum}"));
    }
    if let Some(maximum) = &field_meta.exclusive_maximum {
        push_constraint("max_exclusive", format!("{db_col_sql} < {maximum}"));
    }
    let length_function = if backend == BackendKind::Postgres && is_byte_vec_type(field_type) {
        "octet_length"
    } else {
        "length"
    };
    if let Some(minimum) = field_meta.min_length {
        push_constraint(
            "min_length",
            format!("{length_function}({db_col_sql}) >= {minimum}"),
        );
    }
    if let Some(maximum) = field_meta.max_length {
        push_constraint(
            "max_length",
            format!("{length_function}({db_col_sql}) <= {maximum}"),
        );
    }
    if !field_meta.one_of.is_empty() {
        let values = field_meta
            .one_of
            .iter()
            .map(|value| format!("'{}'", value.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(", ");
        push_constraint("one_of", format!("{db_col_sql} IN ({values})"));
    }
    for (constraint_name, operator, comparison_field) in [
        ("gte_field", ">=", &field_meta.gte_field),
        ("gt_field", ">", &field_meta.gt_field),
        ("lte_field", "<=", &field_meta.lte_field),
        ("lt_field", "<", &field_meta.lt_field),
    ] {
        let Some(other_rust_field) = comparison_field else {
            continue;
        };
        let other = parsed_fields
            .iter()
            .find(|parsed| {
                parsed
                    .field
                    .ident
                    .as_ref()
                    .is_some_and(|ident| ident == other_rust_field)
            })
            .ok_or_else(|| {
                syn::Error::new(
                    field.span(),
                    format!("{constraint_name} references unknown field `{other_rust_field}`"),
                )
            })?;
        if other.meta.is_relation || other.meta.skip_db {
            return Err(syn::Error::new(
                field.span(),
                format!("{constraint_name} must reference a persisted scalar field"),
            ));
        }
        let other_type = option_inner_type(&other.field.ty).unwrap_or(&other.field.ty);
        if quote! { #constraint_type }.to_string().replace(' ', "")
            != quote! { #other_type }.to_string().replace(' ', "")
        {
            return Err(syn::Error::new(
                field.span(),
                format!("{constraint_name} requires fields with the same scalar type"),
            ));
        }
        let other_column = other
            .meta
            .db_column
            .clone()
            .unwrap_or_else(|| other_rust_field.clone());
        let other_column = backend_render_identifier_path(backend, &other_column);
        push_constraint(
            constraint_name,
            format!("{db_col_sql} {operator} {other_column}"),
        );
    }

    // Determine SQL type and nullability
    let is_nullable = is_option_type(field_type);
    let is_pk = field_meta.is_primary_key;
    let is_unique = field_meta.unique;
    let is_generated = field_meta
        .auto_generated
        .map(super::metadata::AutoGeneratedMode::is_generated)
        .unwrap_or(field_meta.is_primary_key && rust_name == "id");
    let backup_policy = backup_policy_tokens(field_meta.backup_policy.as_deref(), field.span())?;
    let logical_type = if backend == BackendKind::Postgres && field_meta.time_offset_datetime {
        quote! { ::graphql_orm::graphql::orm::BackupValueKind::DateTime }
    } else {
        backup_value_kind_tokens(field_type, &field_meta)
    };
    let mut sql_type = rust_type_to_sql_type(backend, field_type, &field_meta);
    let mut mssql_bin2_unicode =
        backend == BackendKind::Mssql && field_meta.enum_text && field_meta.mssql_type.is_none();
    if backend == BackendKind::Mssql
        && field_meta.mssql_type.is_none()
        && sql_type == "NVARCHAR(MAX)"
        && is_plain_string_type(field_type)
        && !field_meta.is_json_field
        && mssql_key_fields.contains(&rust_name)
    {
        sql_type = MSSQL_INDEXABLE_STRING.to_string();
        if entity_meta.exact_string_filters {
            sql_type.push_str(" COLLATE Latin1_General_100_BIN2");
            mssql_bin2_unicode = true;
        }
    }
    let decimal_tokens = field_meta
        .decimal
        .map(|_| {
            let definition = decimal_definition_tokens(&field_meta);
            quote! { ::core::option::Option::Some(#definition) }
        })
        .unwrap_or_else(|| quote! { ::core::option::Option::None });
    let spatial_tokens = if let Some(spatial) = &field_meta.spatial {
        if backend == BackendKind::Mssql {
            return Err(syn::Error::new(
                field.span(),
                "spatial fields are currently supported for backend = \"postgres\" and backend = \"sqlite\"",
            ));
        }
        if !cfg!(feature = "spatial") {
            return Err(syn::Error::new(
                field.span(),
                "spatial fields require the graphql-orm spatial feature",
            ));
        }
        if !is_serde_json_value_or_option(field_type) {
            return Err(syn::Error::new(
                field.span(),
                "spatial fields must use serde_json::Value or Option<serde_json::Value>",
            ));
        }
        let geometry_type = spatial_geometry_type_tokens(&spatial.geometry_type, field.span())?;
        let srid = spatial.srid;
        if spatial.index && backend == BackendKind::Postgres {
            let index_name =
                bounded_generated_identifier(format!("idx_{}_{}_spatial", raw_table_name, db_col));
            let col = syn::LitStr::new(&db_col, field.span());
            index_defs.push(quote! {
                ::graphql_orm::graphql::orm::IndexDef::spatial_gist(#index_name, &[#col])
            });
        }
        if backend == BackendKind::Postgres {
            column_names.push(format!(
                "ST_AsGeoJSON({}, 9, 8)::text AS {}",
                db_col_sql, db_col_sql
            ));
            search_column_names.push(format!(
                "ST_AsGeoJSON({qualified_db_col_sql}, 9, 8)::text AS {column_part}"
            ));
        } else {
            column_names.push(db_col_sql.clone());
            search_column_names.push(qualified_db_col_sql.clone());
        }
        quote! {
            ::core::option::Option::Some(::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid))
        }
    } else if field_meta.mssql_money {
        column_names.push(format!(
            "CAST({db_col_sql} AS DECIMAL(19,4)) AS {db_col_sql}"
        ));
        search_column_names.push(format!(
            "CAST({qualified_db_col_sql} AS DECIMAL(19,4)) AS {column_part}"
        ));
        quote! { ::core::option::Option::None }
    } else {
        column_names.push(db_col_sql.clone());
        search_column_names.push(qualified_db_col_sql.clone());
        quote! { ::core::option::Option::None }
    };
    let search_tokens = if let Some(search) = &field_meta.search {
        if !is_string_type(field_type) {
            return Err(syn::Error::new(
                field.span(),
                "graphql_orm(searchable(...)) is only supported on String or Option<String> fields",
            ));
        }
        if !graphql_output_is_statically_readable(
            field,
            &field_meta,
            owns_graphql_output,
            &input.attrs,
            true,
        ) {
            return Err(syn::Error::new(
                field.span(),
                "unreadable fields cannot be full-text searchable",
            ));
        }
        if field_meta.read_policy.is_some() && search.policy.is_none() {
            return Err(syn::Error::new(
                field.span(),
                "searchable fields with read_policy require searchable(policy = \"...\")",
            ));
        }
        let weight = search_weight_tokens(&search.weight, field.span())?;
        let alias = option_lit_tokens(search.alias.as_deref(), field.span());
        let policy = option_lit_tokens(search.policy.as_deref(), field.span());
        search_field_defs.push(quote! {
            ::graphql_orm::graphql::orm::SearchFieldDef {
                field_name: #rust_name,
                column_name: #db_col,
                weight: #weight,
                alias: #alias,
                policy: #policy,
            }
        });
        let chunk_value = if is_option_type(field_type) {
            quote! { self.#field_name.as_deref() }
        } else {
            quote! { ::core::option::Option::Some(self.#field_name.as_str()) }
        };
        search_document_chunks.push(quote! {
            if let ::core::option::Option::Some(value) = #chunk_value {
                if !value.trim().is_empty() {
                    chunks.push(::graphql_orm::graphql::orm::SearchDocumentChunk {
                        source: ::graphql_orm::graphql::orm::SearchDocumentSource::Field {
                            field_name: #rust_name,
                        },
                        weight: #weight,
                        text: value.to_string(),
                    });
                }
            }
        });
        quote! {
            ::core::option::Option::Some(::graphql_orm::graphql::orm::SearchFieldDef {
                field_name: #rust_name,
                column_name: #db_col,
                weight: #weight,
                alias: #alias,
                policy: #policy,
            })
        }
    } else {
        quote! { ::core::option::Option::None }
    };
    if !field_meta.search_json.is_empty() {
        if !field_meta.is_json_field {
            return Err(syn::Error::new(
                field.span(),
                "graphql_orm(search_json(...)) requires a field marked #[graphql_orm(json)]",
            ));
        }
        if !graphql_output_is_statically_readable(
            field,
            &field_meta,
            owns_graphql_output,
            &input.attrs,
            true,
        ) {
            return Err(syn::Error::new(
                field.span(),
                "unreadable fields cannot use full-text search_json paths",
            ));
        }
        for search_json in &field_meta.search_json {
            if field_meta.read_policy.is_some() && search_json.policy.is_none() {
                return Err(syn::Error::new(
                    field.span(),
                    "search_json fields with read_policy require search_json(policy = \"...\")",
                ));
            }
            let weight = search_weight_tokens(&search_json.weight, field.span())?;
            let path = syn::LitStr::new(&search_json.path, field.span());
            let policy = option_lit_tokens(search_json.policy.as_deref(), field.span());
            search_json_path_defs.push(quote! {
                ::graphql_orm::graphql::orm::SearchJsonPathDef {
                    field_name: #rust_name,
                    column_name: #db_col,
                    path: #path,
                    weight: #weight,
                    policy: #policy,
                }
            });
            search_document_chunks.push(quote! {
                    if let ::core::result::Result::Ok(value) = ::graphql_orm::serde_json::to_value(&self.#field_name) {
                        let text = ::graphql_orm::graphql::orm::search_json_path_text(&value, #path);
                        if !text.trim().is_empty() {
                            chunks.push(::graphql_orm::graphql::orm::SearchDocumentChunk {
                                source: ::graphql_orm::graphql::orm::SearchDocumentSource::JsonPath {
                                    field_name: #rust_name,
                                    path: #path,
                                },
                                weight: #weight,
                                text,
                            });
                        }
                    }
                });
        }
    }
    if field_meta.suppress_implicit_default
        && rust_name != "created_at"
        && rust_name != "updated_at"
        && !field_meta.host_managed_timestamp
    {
        return Err(syn::Error::new(
            field.span(),
            "default = false only suppresses the implicit created_at or updated_at default",
        ));
    }
    let explicit_default = match (field_meta.default.as_deref(), field_meta.decimal) {
        (Some(value), Some((precision, scale))) => Some(decimal_default_sql(
            backend,
            value,
            precision,
            scale,
            field.span(),
        )?),
        (Some(value), None) => Some(value.to_owned()),
        (None, _) => None,
    };
    let default_val = explicit_default.or_else(|| {
        if !field_meta.suppress_implicit_default
            && (rust_name == "created_at" || rust_name == "updated_at")
        {
            Some(
                if field_meta.time_offset_datetime {
                    backend_current_offset_datetime_expr(backend)
                } else if is_string_type(field_type)
                    || field_meta
                        .mssql_type
                        .as_deref()
                        .is_some_and(is_mssql_string_type)
                {
                    backend_current_timestamp_expr(backend, native_timestamp_column(&field_meta))
                } else {
                    backend_current_epoch_expr(backend)
                }
                .to_string(),
            )
        } else {
            None
        }
    });

    // Build column definition
    let default_expr = match default_val {
        Some(d) => {
            let lit = syn::LitStr::new(&d, proc_macro2::Span::call_site());
            quote! { ::core::option::Option::Some(#lit) }
        }
        None => quote! { ::core::option::Option::None },
    };
    let is_readable =
        scalar_output_is_readable(field, &field_meta, owns_graphql_output, &input.attrs);
    let filter_exposure = field_meta.filter_exposure();
    let order_exposure = field_meta.order_exposure();
    // Keep public filter/sort flags true only for publicly exposed predicates so
    // `RuntimeSchema::from_static_entities` never leaks repository-only columns,
    // while recording `is_repository_filterable` / `is_repository_sortable` for
    // automatic predicate index generation and trusted repository conversion.
    let is_filterable = filter_exposure.is_public();
    let is_repository_filterable = filter_exposure.is_enabled();
    let is_sortable = order_exposure.is_public();
    let is_repository_sortable = order_exposure.is_enabled();
    let is_date_time = field_meta.is_date_field;

    if let Some(sql_type) = &field_meta.mssql_type {
        mssql_parameter_types.push(quote! { (#db_col_sql, #sql_type) });
    }
    column_defs.push(quote! {
        ::graphql_orm::graphql::orm::ColumnDef {
            name: #db_col,
            rust_name: #rust_name,
            api_name: #graphql_name,
            sql_type: #sql_type,
            decimal: #decimal_tokens,
            spatial: #spatial_tokens,
            search: #search_tokens,
            logical_type: #logical_type,
            nullable: #is_nullable,
            is_primary_key: #is_pk,
            is_unique: #is_unique,
            is_generated: #is_generated,
            is_readable: #is_readable,
            is_filterable: #is_filterable,
            is_repository_filterable: #is_repository_filterable,
            is_sortable: #is_sortable,
            is_repository_sortable: #is_repository_sortable,
            is_date_time: #is_date_time,
            backup_policy: #backup_policy,
            default: #default_expr,
            references: ::core::option::Option::None,
        }
    });

    let has_explicit_pk = parsed_fields.iter().any(|parsed| {
        !parsed.meta.is_relation && !parsed.meta.skip_db && parsed.meta.is_primary_key
    });
    let is_effective_pk = field_meta.is_primary_key || (!has_explicit_pk && rust_name == "id");
    if is_effective_pk {
        sort_key_pk_binds.push(crate::operations::sql_binds::push_field_sql_value_tokens(
            backend,
            struct_name,
            quote! { self.#field_name.clone() },
            field_type,
            &field_meta,
            quote! { ::graphql_orm::sqlx::Error },
        ));
    }

    let mut sort_key_order_col_sql: Option<String> = None;
    if let Some(normalizer) = &field_meta.sort_normalizer {
        let shadow_col = field_meta
            .resolved_sort_column(&db_col)
            .expect("sort_normalizer present");
        let shadow_col_sql = backend_render_identifier_path(backend, &shadow_col);
        sort_key_order_col_sql = Some(shadow_col_sql);
        let backend_enum_tokens = match backend {
            BackendKind::Sqlite => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Sqlite },
            BackendKind::Postgres => {
                quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Postgres }
            }
            BackendKind::Mssql => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Mssql },
        };
        let shadow_backup_policy = match field_meta.backup_policy.as_deref() {
            Some("exclude" | "redact") => {
                quote! { ::graphql_orm::graphql::orm::ColumnBackupPolicy::Exclude }
            }
            _ => quote! { ::graphql_orm::graphql::orm::ColumnBackupPolicy::Include },
        };
        // Ordering invariant: the source `ColumnDef` above MUST precede this
        // shadow `ColumnDef` in `columns()`. Both entries share `rust_name` so
        // `sensitive` redaction and backup override propagation can pair them,
        // while `find(|c| c.rust_name == ...)` consumers expect the source column
        // first.
        column_defs.push(quote! {
            ::graphql_orm::graphql::orm::ColumnDef {
                name: #shadow_col,
                rust_name: #rust_name,
                api_name: "",
                sql_type: ::graphql_orm::graphql::orm::__sort_key_sql_type(
                    #backend_enum_tokens,
                    <#normalizer as ::graphql_orm::graphql::orm::SortNormalizer<str>>::MAX_LEN,
                ),
                decimal: ::core::option::Option::None,
                spatial: ::core::option::Option::None,
                search: ::core::option::Option::None,
                logical_type: ::graphql_orm::graphql::orm::BackupValueKind::Bytes,
                nullable: true,
                is_primary_key: false,
                is_unique: false,
                is_generated: false,
                is_readable: false,
                is_filterable: false,
                is_repository_filterable: false,
                is_sortable: false,
                is_repository_sortable: false,
                is_date_time: false,
                backup_policy: #shadow_backup_policy,
                default: ::core::option::Option::None,
                references: ::core::option::Option::None,
            }
        });
        let shadow_idx_name = bounded_generated_identifier(format!(
            "idx_{}_{}",
            sanitize_generated_identifier_part(&ctx.raw_table_name, "table"),
            sanitize_generated_identifier_part(&shadow_col, "column"),
        ));
        index_defs.push(quote! {
            ::graphql_orm::graphql::orm::IndexDef::new(#shadow_idx_name, &[#shadow_col])
        });
        sort_key_const_asserts.push(quote! {
            const _: () = {
                assert!(
                    <#normalizer as ::graphql_orm::graphql::orm::SortNormalizer<str>>::MAX_LEN >= 1
                        && <#normalizer as ::graphql_orm::graphql::orm::SortNormalizer<str>>::MAX_LEN <= 256,
                    "SortNormalizer::MAX_LEN must be between 1 and 256 bytes",
                );
            };
        });
        sort_key_columns.push(quote! {
            ::graphql_orm::graphql::orm::SortKeyColumn {
                source: #db_col,
                shadow: #shadow_col,
                normalizer_id: <#normalizer as ::graphql_orm::graphql::orm::SortNormalizer<str>>::ID,
                max_len: <#normalizer as ::graphql_orm::graphql::orm::SortNormalizer<str>>::MAX_LEN,
            }
        });
        if is_option_type(field_type) {
            sort_key_binds.push(quote! {
                (
                    #shadow_col,
                    ::graphql_orm::graphql::orm::__sort_key_sql_value::<#normalizer>(
                        self.#field_name.as_deref(),
                    ),
                )
            });
        } else {
            sort_key_binds.push(quote! {
                (
                    #shadow_col,
                    ::graphql_orm::graphql::orm::__sort_key_sql_value_non_null::<#normalizer>(
                        self.#field_name.as_str(),
                    ),
                )
            });
        }
    }

    if field_meta.is_primary_key {
        primary_key_cols.push(db_col_identity.clone());
        primary_key_declarations.push(db_col.clone());
    }

    // Generate WhereInput field for filterable fields
    if filter_exposure.is_enabled()
        && let Some(ref filter_type) = field_meta.filterable
    {
        let filter_field_name = rust_ident_from_graphql_name(&graphql_name, field_name.span())?;
        filter_referenced_field_checks.push(quote! {
            if self.#filter_field_name.is_some() {
                fields.push(#graphql_name);
            }
        });
        if filter_exposure.is_repository_only() {
            repo_only_filter_identity_checks.push(quote! {
                if let ::core::option::Option::Some(ref value) = self.#filter_field_name {
                    ::graphql_orm::graphql::orm::__append_repo_filter_operator_shape(
                        prefix,
                        #rust_name,
                        &::graphql_orm::async_graphql::InputType::to_value(value),
                        __gom_repo_parts,
                    );
                }
            });
        }
        let (input_field, sql_gen, entity_match_gen, is_empty_check, contains_spatial_check) =
            generate_filter_field(
                backend,
                struct_name,
                field_name,
                field_type,
                &graphql_name,
                filter_exposure.is_public(),
                &quote! { __gom_column },
                filter_type,
                &field_meta,
                entity_meta.exact_string_filters,
                mssql_bin2_unicode,
            )?;
        where_input_fields.push(input_field);
        // Unqualified, or `row.<column>` for the row `_gom_table`
        // names, the column delimited as generated DDL and DML
        // address it (#796).
        let (bind_start, bind_types) = match &field_meta.mssql_type {
            Some(sql_type) if matches!(sql_type.as_str(), "TINYINT" | "SMALLINT" | "INT") => (
                quote! { let bind_start = values.len(); },
                quote! {
                    for value in &mut values[bind_start..] {
                        *value = ::std::mem::replace(
                            value, ::graphql_orm::graphql::orm::SqlValue::Null
                        ).with_mssql_type(#sql_type);
                    }
                },
            ),
            _ => (quote! {}, quote! {}),
        };
        filter_to_sql.push(quote! {
                    {
                        let __gom_bound_column;
                        let __gom_column: &str = match _gom_table {
                            ::core::option::Option::Some(table) => {
                                __gom_bound_column = <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT
                                    .row_bound_filter_column(table, #db_col_sql);
                                &__gom_bound_column
                            }
                            ::core::option::Option::None => #db_col_sql,
                        };
                        #bind_start
                        #sql_gen
                        #bind_types
                    }
                });
        filter_to_entity_match.push(entity_match_gen);
        filter_is_empty_checks.push(is_empty_check);
        filter_contains_spatial_checks.push(contains_spatial_check);
        if filter_type == "date" {
            closure_stability_checks.push(quote! {
                        self.#filter_field_name.as_ref().is_none_or(|filter| !filter.has_calendar_predicate())
                    });
        }
        // Each of these filters bounds its own operands (#455).
        if matches!(
            filter_type.as_str(),
            "date" | "int64" | "string" | "number" | "uuid" | "bytes" | "enum"
        ) {
            let validate = if filter_type == "date"
                && backend == BackendKind::Postgres
                && field_meta.time_offset_datetime
            {
                quote! { filter.validate_postgres_offset_datetime()?; }
            } else {
                quote! { filter.validate()?; }
            };
            filter_validation_checks.push(quote! {
                if let ::core::option::Option::Some(filter) = &self.#filter_field_name {
                    #validate
                }
            });
        }
    }

    // Generate OrderByInput field for sortable fields
    if order_exposure.is_enabled() {
        let order_field_name = rust_ident_from_graphql_name(&graphql_name, field_name.span())?;
        if !order_by_graphql_names.insert(graphql_name.clone()) {
            return Err(syn::Error::new_spanned(
                field,
                format!("duplicate generated ordering field `{graphql_name}`"),
            ));
        }
        if !order_by_rust_names.insert(order_field_name.to_string()) {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "ordering field `{graphql_name}` conflicts with another generated Rust order-input field"
                ),
            ));
        }
        let order_col_sql = sort_key_order_col_sql.unwrap_or_else(|| db_col_sql.clone());
        sortable_columns.push((order_field_name.clone(), order_col_sql));
        order_referenced_field_checks.push(quote! {
            if self.#order_field_name.is_some() {
                fields.push(#graphql_name);
            }
        });
        let order_graphql_attr = if order_exposure.is_public() {
            *public_order_by_field_count += 1;
            quote! { #[graphql(name = #graphql_name)] }
        } else {
            quote! { #[graphql(skip)] }
        };
        order_by_fields.push(quote! {
                #order_graphql_attr
                pub #order_field_name: ::core::option::Option<::graphql_orm::graphql::orm::OrderDirection>,
            });
    }

    if field_meta.graphql_readable() {
        let getter_name = field_name;
        let description = field_meta
            .description
            .as_deref()
            // Field metadata supplies a description or a generated fallback.
            .expect("field descriptions are resolved during parsing");
        let subscribe_check = if field_meta.subscribe {
            quote! {}
        } else {
            quote! {
                if ctx.query_env.operation.node.ty
                    == ::graphql_orm::async_graphql::parser::types::OperationType::Subscription
                {
                    return ::core::result::Result::Err(::graphql_orm::async_graphql::Error::new(::std::format!(
                        "Field {}.{} is not available in subscriptions",
                        #entity_name_lit,
                        #graphql_name,
                    )));
                }
            }
        };
        let policy_record =
            if identity_only && legacy_graphql_complex && entity_meta.compose_complex_object {
                quote! { self.0 }
            } else {
                quote! { self }
            };
        // One rule on every generated path: the field read decision is
        // asked for each field, with its declared key or `None`.
        let policy_key = match &field_meta.read_policy {
            Some(policy_key) => quote! { ::core::option::Option::Some(#policy_key) },
            None => quote! { ::core::option::Option::None },
        };
        let policy_check = quote! {
            db.ensure_readable_field(
                ctx,
                #entity_name_lit,
                #graphql_name,
                #policy_key,
                ::core::option::Option::Some(#policy_record as &(dyn ::std::any::Any + Send + Sync)),
            ).await
            .map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
        };
        let (return_type, return_expr, scalar_read_this) = if field_meta.time_offset_datetime {
            let value = if is_option_type(field_type) {
                quote! { self.#field_name }
            } else {
                quote! { ::core::option::Option::Some(self.#field_name) }
            };
            let value_this = if is_option_type(field_type) {
                quote! { this.#field_name }
            } else {
                quote! { ::core::option::Option::Some(this.#field_name) }
            };
            (
                quote! { #field_type },
                quote! {
                    if let ::core::option::Option::Some(value) = #value {
                        ::graphql_orm::graphql::orm::validate_offset_datetime(value)
                            .map_err(::graphql_orm::graphql::errors::graphql_internal_error)?;
                    }
                    ::core::result::Result::Ok(self.#field_name)
                },
                quote! {
                    if let ::core::option::Option::Some(value) = #value_this {
                        ::graphql_orm::graphql::orm::validate_offset_datetime(value)
                            .map_err(::graphql_orm::graphql::errors::graphql_internal_error)?;
                    }
                    ::core::result::Result::Ok(
                        ::graphql_orm::graphql::wrapper_object::ScalarValue::Borrowed(&this.#field_name),
                    )
                },
            )
        } else if field_meta.spatial.is_some() {
            if is_option_type(field_type) {
                (
                    quote! { ::core::option::Option<::graphql_orm::async_graphql::Json<::graphql_orm::serde_json::Value>> },
                    quote! { ::core::result::Result::Ok(self.#field_name.clone().map(::graphql_orm::async_graphql::Json)) },
                    quote! {
                        ::core::result::Result::Ok(
                            ::graphql_orm::graphql::wrapper_object::ScalarValue::Owned(
                                ::std::boxed::Box::new(this.#field_name.clone().map(::graphql_orm::async_graphql::Json)),
                            ),
                        )
                    },
                )
            } else {
                (
                    quote! { ::graphql_orm::async_graphql::Json<::graphql_orm::serde_json::Value> },
                    quote! { ::core::result::Result::Ok(::graphql_orm::async_graphql::Json(self.#field_name.clone())) },
                    quote! {
                        ::core::result::Result::Ok(
                            ::graphql_orm::graphql::wrapper_object::ScalarValue::Owned(
                                ::std::boxed::Box::new(::graphql_orm::async_graphql::Json(this.#field_name.clone())),
                            ),
                        )
                    },
                )
            }
        } else {
            (
                quote! { #field_type },
                quote! { ::core::result::Result::Ok(self.#field_name.clone()) },
                quote! {
                    ::core::result::Result::Ok(
                        ::graphql_orm::graphql::wrapper_object::ScalarValue::Borrowed(&this.#field_name),
                    )
                },
            )
        };
        object_field_names.push(graphql_name.clone());
        let scalar_policy = if plain_object {
            let subscribable = field_meta.subscribe;
            let policy = quote! {
                ::graphql_orm::graphql::wrapper_object::ScalarFieldPolicy {
                    entity: #entity_name_lit,
                    field: #graphql_name,
                    key: #policy_key,
                    subscribable: #subscribable,
                }
            };
            scalar_object_fields.push(crate::scalar_object::Field {
                name: graphql_name.clone(),
                description: description.to_owned(),
                output_type: return_type.clone(),
                read_this: scalar_read_this.clone(),
                auth: crate::scalar_object::FieldAuth::Field(policy.clone()),
            });
            Some(policy)
        } else {
            None
        };
        object_field_methods.push(quote! {
            #[doc = #description]
            #[graphql(name = #graphql_name)]
            async fn #getter_name(
                &self,
                ctx: &::graphql_orm::async_graphql::Context<'_>,
            ) -> ::graphql_orm::async_graphql::Result<#return_type> {
                let db = ::graphql_orm::db::request_record_database::<_, #backend_marker>(ctx, #policy_record)?;
                #subscribe_check
                #policy_check
                #return_expr
            }
        });
        if managed_version_api_name.as_deref() == Some(graphql_name.as_str()) {
            let record_version_description = format!(
                "Managed record version of this {struct_name}: the value of `{graphql_name}`, advanced by every generated write."
            );
            if let Some(policy) = scalar_policy {
                scalar_object_fields.push(crate::scalar_object::Field {
                    name: RECORD_VERSION_FIELD.to_owned(),
                    description: record_version_description.clone(),
                    output_type: return_type.clone(),
                    read_this: scalar_read_this,
                    auth: crate::scalar_object::FieldAuth::Field(policy),
                });
            }
            let method = quote! {
                #[doc = #record_version_description]
                #[graphql(name = "RecordVersion")]
                async fn __gom_record_version(
                    &self,
                    ctx: &::graphql_orm::async_graphql::Context<'_>,
                ) -> ::graphql_orm::async_graphql::Result<#return_type> {
                    let db = ::graphql_orm::db::request_record_database::<_, #backend_marker>(ctx, #policy_record)?;
                    #subscribe_check
                    #policy_check
                    #return_expr
                }
            };
            object_field_names.push(RECORD_VERSION_FIELD.to_owned());
            object_field_methods.push(method.clone());
            identity_field_methods.push(method);
            identity_field_names.push(RECORD_VERSION_FIELD);
        }
    }

    // Generate FromSqlRow field assignment
    let row_assignment = generate_row_field_assignment(
        backend,
        struct_name,
        field_name,
        field_type,
        &db_col,
        &field_meta,
    )?;
    from_row_fields.push(row_assignment);

    Ok(())
}

pub(super) fn collect_derived_scalars(
    ctx: &EntityCodegenContext<'_>,
    derived_column_infos: &[crate::derived_scalar::DerivedColumnInfo<'_>],
    accum: &mut EntityCodegenAccum,
) -> syn::Result<()> {
    let struct_name = ctx.struct_name;
    let backend = ctx.backend;
    let backend_marker = &ctx.backend_marker;
    let entity_name_lit = &ctx.entity_name_lit;
    let entity_classification = ctx.entity_classification.as_str();
    let plain_object = ctx.plain_object;
    let resolved_derived_scalars = &ctx.resolved_derived_scalars;

    let EntityCodegenAccum {
        object_field_names,
        where_input_fields,
        order_by_fields,
        public_order_by_field_count,
        filter_to_sql,
        filter_to_entity_match,
        filter_is_empty_checks,
        filter_validation_checks,
        filter_referenced_field_checks,
        order_referenced_field_checks,
        order_by_graphql_names,
        order_by_rust_names,
        object_field_methods,
        scalar_object_fields,
        repository_field_policy_defs,
        subscription_field_policy_arms,
        semantic_field_defs,
        derived_scalar_definitions,
        derived_scalar_entity_methods,
        derived_filter_present_checks,
        derived_clock_filter_present_checks,
        derived_order_field_variants,
        derived_order_field_arms,
        derived_order_present_checks,
        derived_order_clock_checks,
        derived_order_sort_arms,
        ..
    } = accum;

    for derived in resolved_derived_scalars {
        let rust_ident = &derived.rust_ident;
        let rust_name = &derived.rust_name;
        let graphql_name = &derived.graphql_name;
        let description = &derived.description;
        let filter_struct = &derived.filter_struct_name;
        let sql_method = derived.sql_expr_method_ident();
        let eval_method = derived.eval_method_ident();
        let out_ty = derived.output_type_tokens();
        let read_policy_tokens = match &derived.read_policy {
            Some(policy) => quote! { ::core::option::Option::Some(#policy) },
            None => quote! { ::core::option::Option::None },
        };
        let authorized_api_names = derived.authorized_api_names(derived_column_infos);

        derived_scalar_definitions
            .push(crate::derived_scalar::emit_filter_struct(derived, backend));
        derived_scalar_entity_methods.push(crate::derived_scalar::emit_entity_methods(
            derived,
            derived_column_infos,
            backend,
        ));

        if plain_object {
            scalar_object_fields.push(crate::derived_scalar::emit_scalar_object_field(
                derived,
                derived_column_infos,
                entity_name_lit,
            ));
        }
        object_field_names.push(graphql_name.clone());
        object_field_methods.push(crate::derived_scalar::emit_object_getter(
            derived,
            derived_column_infos,
            entity_name_lit,
            backend_marker,
        ));

        let derived_sensitive = derived
            .referenced_column_indices
            .iter()
            .any(|&idx| derived_column_infos[idx].sensitive);
        repository_field_policy_defs.push(quote! {
            ::graphql_orm::graphql::orm::RepositoryFieldPolicyDef {
                rust_name: #rust_name,
                api_name: #graphql_name,
                read_policy: #read_policy_tokens,
                write_policy: ::core::option::Option::None,
                sensitive: #derived_sensitive,
            }
        });
        subscription_field_policy_arms.push(quote! {
            #graphql_name => ::core::option::Option::Some((#graphql_name, #derived_sensitive, #read_policy_tokens)),
        });

        let has_field_policy = derived.read_policy.is_some()
            || derived
                .referenced_column_indices
                .iter()
                .any(|&idx| derived_column_infos[idx].read_policy.is_some());
        // `parse_graphql_type` reads every name it does not know as an object,
        // which is no filter operand. A derived enum without a filter keeps
        // that kind, because its metadata could be read before.
        let derived_type_parser = if derived.enum_type.is_some() && derived.filterable {
            quote! { __parse_graphql_enum_type }
        } else {
            quote! { parse_graphql_type }
        };
        let derived_filter_input = if derived.filterable {
            let filter_type_name = filter_struct.to_string();
            let op_eq =
                crate::naming::apply_graphql_case("eq", crate::naming::selected_field_case());
            let op_ne =
                crate::naming::apply_graphql_case("ne", crate::naming::selected_field_case());
            let op_in =
                crate::naming::apply_graphql_case("in_list", crate::naming::selected_field_case());
            let op_not_in =
                crate::naming::apply_graphql_case("not_in", crate::naming::selected_field_case());
            quote! {
                ::core::option::Option::Some(
                    ::graphql_orm::graphql::orm::GraphqlSemanticFilterInputMetadata::new(
                        ::graphql_orm::graphql::orm::GraphqlSemanticTypeRef::named(
                            #filter_type_name,
                            ::graphql_orm::graphql::orm::GraphqlSemanticTypeKind::Object,
                            true,
                        ),
                        ::graphql_orm::graphql::orm::#derived_type_parser(
                            &<#out_ty as ::graphql_orm::async_graphql::OutputType>::qualified_type_name(),
                        ).expect("derived scalar output type must be valid"),
                        ::std::vec![
                            ::graphql_orm::graphql::orm::GraphqlSemanticFilterInputOperator {
                                graphql_name: ::std::string::String::from(#op_eq),
                                operator: ::graphql_orm::graphql::orm::GraphqlSemanticFilterOperator::Equal,
                                operand_type: ::graphql_orm::graphql::orm::#derived_type_parser(
                                    &<::core::option::Option<#out_ty> as ::graphql_orm::async_graphql::InputType>::qualified_type_name(),
                                ).expect("derived scalar eq operand type must be valid"),
                            },
                            ::graphql_orm::graphql::orm::GraphqlSemanticFilterInputOperator {
                                graphql_name: ::std::string::String::from(#op_ne),
                                operator: ::graphql_orm::graphql::orm::GraphqlSemanticFilterOperator::NotEqual,
                                operand_type: ::graphql_orm::graphql::orm::#derived_type_parser(
                                    &<::core::option::Option<#out_ty> as ::graphql_orm::async_graphql::InputType>::qualified_type_name(),
                                ).expect("derived scalar ne operand type must be valid"),
                            },
                            ::graphql_orm::graphql::orm::GraphqlSemanticFilterInputOperator {
                                graphql_name: ::std::string::String::from(#op_in),
                                operator: ::graphql_orm::graphql::orm::GraphqlSemanticFilterOperator::In,
                                operand_type: ::graphql_orm::graphql::orm::#derived_type_parser(
                                    &<::core::option::Option<::std::vec::Vec<#out_ty>> as ::graphql_orm::async_graphql::InputType>::qualified_type_name(),
                                ).expect("derived scalar in operand type must be valid"),
                            },
                            ::graphql_orm::graphql::orm::GraphqlSemanticFilterInputOperator {
                                graphql_name: ::std::string::String::from(#op_not_in),
                                operator: ::graphql_orm::graphql::orm::GraphqlSemanticFilterOperator::NotIn,
                                operand_type: ::graphql_orm::graphql::orm::#derived_type_parser(
                                    &<::core::option::Option<::std::vec::Vec<#out_ty>> as ::graphql_orm::async_graphql::InputType>::qualified_type_name(),
                                ).expect("derived scalar notIn operand type must be valid"),
                            },
                        ],
                        ::std::vec::Vec::new(),
                    ).expect("derived scalar semantic filter metadata must be valid")
                )
            }
        } else {
            quote! { ::core::option::Option::None }
        };
        let derived_sortable = derived.sortable;
        let mut derived_classification = entity_classification;
        for &idx in &derived.referenced_column_indices {
            if let Some(src_cls) = derived_column_infos[idx].classification.as_deref()
                && semantic_classification_rank(src_cls)
                    > semantic_classification_rank(derived_classification)
            {
                derived_classification = src_cls;
            }
        }
        let derived_classification_tokens =
            semantic_classification_tokens(derived_classification, derived.name_span)?;
        let derived_non_exportable = derived_sensitive
            || derived_classification == "secret"
            || derived
                .referenced_column_indices
                .iter()
                .any(|&idx| derived_column_infos[idx].non_exportable);
        let derived_export_tokens = if derived_non_exportable {
            quote! { ::graphql_orm::graphql::orm::GraphqlSemanticExport::NeverExport }
        } else {
            quote! { ::graphql_orm::graphql::orm::GraphqlSemanticExport::Exportable }
        };
        semantic_field_defs.push(quote! {
            ::graphql_orm::graphql::orm::__gom_semantic_field(
                ::graphql_orm::graphql::orm::GraphqlSemanticFieldMetadata {
                    field_name: ::std::string::String::from(#graphql_name),
                    description: ::std::string::String::from(#description),
                    type_ref: ::graphql_orm::graphql::orm::#derived_type_parser(
                        &<#out_ty as ::graphql_orm::async_graphql::OutputType>::qualified_type_name(),
                    ).expect("derived scalar output type must be valid"),
                    selectable: true,
                    filter_operators: ::std::vec::Vec::new(),
                    filter_input: #derived_filter_input,
                    sortable: #derived_sortable,
                    groupable: false,
                    aggregate_operators: ::std::vec::Vec::new(),
                    aggregate_value_kind: ::core::option::Option::None,
                    relationship: ::core::option::Option::None,
                    classification: #derived_classification_tokens,
                    export: #derived_export_tokens,
                    has_field_policy: #has_field_policy,
                }
            )
        });

        if derived.filterable {
            where_input_fields.push(quote! {
                #[graphql(name = #graphql_name)]
                pub #rust_ident: ::core::option::Option<#filter_struct>,
            });
            filter_is_empty_checks.push(quote! {
                if self.#rust_ident.is_some() {
                    return false;
                }
            });
            filter_validation_checks.push(quote! {
                if let ::core::option::Option::Some(ref f) = self.#rust_ident {
                    f.validate()?;
                }
            });
            filter_referenced_field_checks.push(quote! {
                if self.#rust_ident.is_some() {
                    #(fields.push(#authorized_api_names);)*
                }
            });
            derived_filter_present_checks.push(quote! { self.#rust_ident.is_some() });
            if derived.uses_clock {
                derived_clock_filter_present_checks.push(quote! { self.#rust_ident.is_some() });
            }
            let clock_arg = if derived.uses_clock {
                quote! {
                    let ::core::option::Option::Some(__gom_c) = _gom_clock else {
                        conditions.push("1 = 0".to_owned());
                        return (conditions, values);
                    };
                    ::core::option::Option::Some(__gom_c)
                }
            } else {
                quote! { ::core::option::Option::None }
            };
            filter_to_sql.push(quote! {
                if let ::core::option::Option::Some(ref f) = self.#rust_ident {
                    let __gom_c_opt = { #clock_arg };
                    let (__gom_expr, __gom_expr_binds) = #struct_name::#sql_method(
                        <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT,
                        _gom_table,
                        __gom_c_opt,
                    );
                    let __gom_eq = f.eq.as_ref().map(#filter_struct::__gom_to_sql_value);
                    let __gom_ne = f.ne.as_ref().map(#filter_struct::__gom_to_sql_value);
                    let __gom_in = f.in_list.as_ref().map(|list| {
                        list.iter()
                            .map(#filter_struct::__gom_to_sql_value)
                            .collect::<::std::vec::Vec<_>>()
                    });
                    let __gom_not_in = f.not_in.as_ref().map(|list| {
                        list.iter()
                            .map(#filter_struct::__gom_to_sql_value)
                            .collect::<::std::vec::Vec<_>>()
                    });
                    ::graphql_orm::graphql::orm::__gom_render_derived_eq_in_filter(
                        <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT,
                        &__gom_expr,
                        &__gom_expr_binds,
                        __gom_eq,
                        __gom_ne,
                        __gom_in.as_deref(),
                        __gom_not_in.as_deref(),
                        &mut conditions,
                        &mut values,
                    );
                }
            });
            let eval_in_memory = if derived.uses_clock {
                quote! {
                    let ::core::option::Option::Some(__gom_c) = _gom_clock else {
                        return ::core::result::Result::Ok(::core::option::Option::None);
                    };
                    entity.#eval_method(__gom_c)
                }
            } else {
                quote! { entity.#eval_method() }
            };
            filter_to_entity_match.push(quote! {
                if let ::core::option::Option::Some(ref f) = self.#rust_ident {
                    let __gom_actual = { #eval_in_memory };
                    if !f.__gom_matches_value(&__gom_actual) {
                        return ::core::result::Result::Ok(::core::option::Option::Some(false));
                    }
                }
            });
        }

        if derived.sortable {
            if !order_by_graphql_names.insert(graphql_name.clone()) {
                return Err(syn::Error::new(
                    derived.name_span,
                    format!("duplicate generated ordering field `{graphql_name}`"),
                ));
            }
            if !order_by_rust_names.insert(rust_name.clone()) {
                return Err(syn::Error::new(
                    derived.name_span,
                    format!(
                        "ordering field `{graphql_name}` conflicts with another generated Rust order-input field"
                    ),
                ));
            }
            let variant = order_field_variant(rust_ident);
            derived_order_field_variants.push(variant.clone());
            derived_order_field_arms.push(quote! {
                Self::#variant => order.#rust_ident = ::core::option::Option::Some(direction),
            });
            *public_order_by_field_count += 1;
            order_by_fields.push(quote! {
                #[graphql(name = #graphql_name)]
                pub #rust_ident: ::core::option::Option<::graphql_orm::graphql::orm::OrderDirection>,
            });
            order_referenced_field_checks.push(quote! {
                if self.#rust_ident.is_some() {
                    #(fields.push(#authorized_api_names);)*
                }
            });
            derived_order_present_checks.push(quote! { self.#rust_ident.is_some() });
            if derived.uses_clock {
                derived_order_clock_checks.push(quote! { self.#rust_ident.is_some() });
            }
            let uses_clock = derived.uses_clock;
            derived_order_sort_arms.push(quote! {
                if let ::core::option::Option::Some(dir) = &self.#rust_ident {
                    if !#uses_clock || _gom_clock.is_some() {
                        let (__gom_expr, __gom_binds) = #struct_name::#sql_method(
                            <#backend_marker as ::graphql_orm::graphql::orm::OrmBackend>::DIALECT,
                            ::core::option::Option::None,
                            _gom_clock,
                        );
                        parts.push(::std::format!("{} {}", __gom_expr, dir.to_sql()));
                        values.extend(__gom_binds);
                    }
                }
            });
        }
    }

    Ok(())
}

pub(super) fn collect_order_expressions(
    ctx: &EntityCodegenContext<'_>,
    accum: &mut EntityCodegenAccum,
) -> syn::Result<()> {
    let struct_name = ctx.struct_name;
    let entity_meta = &ctx.entity_meta;

    let EntityCodegenAccum {
        order_by_fields,
        public_order_by_field_count,
        sortable_columns,
        order_expression_parameter_arms,
        order_expression_context_checks,
        order_by_graphql_names,
        order_by_rust_names,
        ..
    } = accum;

    for order_expression in &entity_meta.order_expressions {
        let graphql_name = &order_expression.name;
        if !order_by_graphql_names.insert(graphql_name.clone()) {
            return Err(syn::Error::new(
                order_expression.name_span,
                format!("duplicate generated ordering field `{graphql_name}`"),
            ));
        }
        let order_field_name =
            rust_ident_from_graphql_name(graphql_name, order_expression.name_span)?;
        if !order_by_rust_names.insert(order_field_name.to_string()) {
            return Err(syn::Error::new(
                order_expression.name_span,
                format!(
                    "ordering field `{graphql_name}` conflicts with another generated Rust order-input field"
                ),
            ));
        }
        let expression = format!("({})", order_expression.expression);
        sortable_columns.push((order_field_name.clone(), expression));
        if let Some(provider) = &order_expression.parameter_provider {
            order_expression_context_checks.push(quote! { self.#order_field_name.is_some() });
            let parameter_names = order_expression
                .parameter_names
                .iter()
                .map(|name| syn::LitStr::new(name, struct_name.span()))
                .collect::<Vec<_>>();
            order_expression_parameter_arms.push(quote! {
                if self.#order_field_name.is_some() {
                    let __graphql_orm_parameters = #provider(ctx)?;
                    #(
                        values.push(__graphql_orm_parameters.require(#parameter_names)?);
                    )*
                }
            });
        }
        *public_order_by_field_count += 1;
        order_by_fields.push(quote! {
            #[graphql(name = #graphql_name)]
            pub #order_field_name: ::core::option::Option<::graphql_orm::graphql::orm::OrderDirection>,
        });
    }

    Ok(())
}
