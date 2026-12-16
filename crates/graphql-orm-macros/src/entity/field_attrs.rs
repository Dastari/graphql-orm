use super::entity_attrs::{parse_string_array_expr, validate_graphql_order_name};
use super::helpers::{
    humanize_identifier, semantic_doc_description, validate_search_json_path,
    validate_search_weight, validate_semantic_classification, validate_semantic_description,
    validate_spatial_geometry_type,
};
use super::metadata::{
    EntityMetadata, FieldMetadata, ParsedField, PredicateExposureOption, RelationConditionMetadata,
    RelationConditionValue, RelationInternalKey, RelationOrderAggregateMetadata,
    RelationServerOnlyKey, SearchFieldMetadata, SearchJsonPathMetadata, SearchRelationMetadata,
    SpatialFieldMetadata,
};
use super::sql_types::{
    chrono_temporal_type, is_mssql_string_type, is_temporal_annotation, option_inner_type,
    parse_mssql_type, type_path_last_ident,
};
use super::visibility::{InternalKeySide, skip_foreign_option};
use crate::Meta;
use crate::naming::graphql_field_name;
use quote::quote;
use syn::Field;
use syn::parse::ParseStream;
use syn::spanned::Spanned;

pub(super) fn parse_relation_columns(input: ParseStream<'_>) -> syn::Result<Vec<String>> {
    let expr: syn::Expr = input.parse()?;
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(lit),
            ..
        }) => Ok(vec![lit.value()]),
        syn::Expr::Array(array) => array
            .elems
            .into_iter()
            .map(|expr| match expr {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(lit),
                    ..
                }) => Ok(lit.value()),
                other => Err(syn::Error::new_spanned(
                    other,
                    "relation column arrays must contain string literals",
                )),
            })
            .collect(),
        other => Err(syn::Error::new_spanned(
            other,
            "relation columns must be a string literal or an array of string literals",
        )),
    }
}

fn parse_relation_condition(
    nested: syn::meta::ParseNestedMeta<'_>,
    member_name: &str,
) -> syn::Result<RelationConditionMetadata> {
    let mut member = None;
    let mut condition_value = None;
    nested.parse_nested_meta(|condition| {
        if condition.path.is_ident(member_name) {
            if member.is_some() {
                return Err(condition.error(format!(
                    "duplicate relation condition `{member_name}`"
                )));
            }
            let value = condition.value()?;
            let literal: syn::LitStr = value.parse()?;
            let literal = literal.value();
            if literal.trim().is_empty() {
                return Err(condition.error(format!(
                    "relation condition `{member_name}` must not be empty"
                )));
            }
            member = Some(literal);
        } else if condition.path.is_ident("equals") {
            if condition_value.is_some() {
                return Err(condition.error("duplicate relation condition `equals`"));
            }
            let value = condition.value()?;
            let literal: syn::Lit = value.parse()?;
            condition_value = Some(match literal {
                syn::Lit::Str(value) => RelationConditionValue::String(value.value()),
                syn::Lit::Int(value) => {
                    RelationConditionValue::Integer(value.base10_parse()?)
                }
                syn::Lit::Float(value) => RelationConditionValue::Float(value.base10_parse()?),
                syn::Lit::Bool(value) => RelationConditionValue::Boolean(value.value),
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "relation condition values must be string, integer, float, or boolean literals",
                    ));
                }
            });
        } else {
            return Err(condition.error("unsupported relation condition option"));
        }
        Ok(())
    })?;

    Ok(RelationConditionMetadata {
        member: member.ok_or_else(|| {
            syn::Error::new(
                nested.path.span(),
                format!("relation condition requires `{member_name}`"),
            )
        })?,
        value: condition_value.ok_or_else(|| {
            syn::Error::new(nested.path.span(), "relation condition requires `equals`")
        })?,
    })
}

pub(crate) fn parse_field_metadata(field: &Field) -> syn::Result<FieldMetadata> {
    let mut meta = FieldMetadata::default();
    let mut propagation_action_span = None;
    let mut filterable_type_declared = false;

    for attr in &field.attrs {
        if let Some(ident) = attr.path().get_ident() {
            match ident.to_string().as_str() {
                "graphql" => {
                    if let Ok(options) = attr.parse_args_with(
                        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                    ) {
                        meta.subscription_custom_resolver |= options.iter().any(|option| {
                            ["guard", "visible", "skip_output", "flatten", "derived"]
                                .iter()
                                .any(|name| option.path().is_ident(name))
                        });
                        // Read `name` wherever it appears; the nested parse
                        // below stops at the first option it does not consume.
                        for option in &options {
                            if let syn::Meta::NameValue(value) = option
                                && value.path.is_ident("name")
                            {
                                meta.graphql_name = Some(crate::composed_identity::string_literal(
                                    &value.value,
                                    "name",
                                )?);
                            }
                        }
                    }
                    attr.parse_nested_meta(|nested| {
                        if nested.path.is_ident("name") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.graphql_name = Some(lit.value());
                        } else if nested.path.is_ident("skip") {
                            // Any `skip` keeps the legacy ORM input exclusion, even
                            // `skip = false`; `has_graphql_object_skip` decides the
                            // object getter. Consume the value so later options parse.
                            if nested.input.peek(syn::Token![=]) {
                                nested.value()?.parse::<syn::LitBool>()?;
                            }
                            meta.skip_input = true;
                            meta.graphql_skip = true;
                        } else {
                            skip_foreign_option(&nested)?;
                        }
                        Ok(())
                    })?;
                }
                "graphql_orm" => {
                    let mut saw_option = false;
                    attr.parse_nested_meta(|nested| {
                        saw_option = true;
                        if nested.path.is_ident("private") {
                            meta.is_private = true;
                            meta.read = false;
                            meta.filter = false;
                            meta.filter_option = Some(PredicateExposureOption::Disabled);
                            meta.order = false;
                            meta.order_option = Some(PredicateExposureOption::Disabled);
                            meta.subscribe = false;
                            meta.skip_input = true;
                        } else if nested.path.is_ident("allow_search_document") {
                            meta.allow_search_document = true;
                            meta.allow_search_document_span = Some(nested.path.span());
                        } else if nested.path.is_ident("propagate_change_action") {
                            return Err(nested.error("propagate_change_action belongs inside #[relation(...)]"));
                        } else if nested.path.is_ident("sensitive") {
                            meta.sensitive = true;
                        } else if nested.path.is_ident("description") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            validate_semantic_description(&lit.value(), lit.span())?;
                            meta.description = Some(lit.value());
                        } else if nested.path.is_ident("classification") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            validate_semantic_classification(&lit.value(), lit.span())?;
                            meta.classification = Some(lit.value());
                        } else if nested.path.is_ident("non_exportable") {
                            meta.non_exportable = true;
                        } else if nested.path.is_ident("version") {
                            if nested.input.peek(syn::Token![=]) {
                                let value = nested.value()?;
                                let lit: syn::LitStr = value.parse()?;
                                match lit.value().as_str() {
                                    "managed" => meta.managed_version = true,
                                    "cas" => {}
                                    _ => {
                                        return Err(syn::Error::new(
                                            lit.span(),
                                            "version accepts \"managed\" or \"cas\"; bare `version` is \"cas\"",
                                        ));
                                    }
                                }
                            }
                            meta.is_version = true;
                            meta.skip_input = true;
                            meta.write = false;
                        } else if nested.path.is_ident("min") {
                            let value = nested.value()?;
                            let lit: syn::Lit = value.parse()?;
                            meta.minimum = Some(match lit {
                                syn::Lit::Int(value) => value.base10_digits().to_string(),
                                syn::Lit::Float(value) => value.base10_digits().to_string(),
                                _ => return Err(syn::Error::new(lit.span(), "min must be numeric")),
                            });
                        } else if nested.path.is_ident("max") {
                            let value = nested.value()?;
                            let lit: syn::Lit = value.parse()?;
                            meta.maximum = Some(match lit {
                                syn::Lit::Int(value) => value.base10_digits().to_string(),
                                syn::Lit::Float(value) => value.base10_digits().to_string(),
                                _ => return Err(syn::Error::new(lit.span(), "max must be numeric")),
                            });
                        } else if nested.path.is_ident("min_exclusive") {
                            let value = nested.value()?;
                            let lit: syn::Lit = value.parse()?;
                            meta.exclusive_minimum = Some(match lit {
                                syn::Lit::Int(value) => value.base10_digits().to_string(),
                                syn::Lit::Float(value) => value.base10_digits().to_string(),
                                _ => {
                                    return Err(syn::Error::new(
                                        lit.span(),
                                        "min_exclusive must be numeric",
                                    ));
                                }
                            });
                        } else if nested.path.is_ident("max_exclusive") {
                            let value = nested.value()?;
                            let lit: syn::Lit = value.parse()?;
                            meta.exclusive_maximum = Some(match lit {
                                syn::Lit::Int(value) => value.base10_digits().to_string(),
                                syn::Lit::Float(value) => value.base10_digits().to_string(),
                                _ => {
                                    return Err(syn::Error::new(
                                        lit.span(),
                                        "max_exclusive must be numeric",
                                    ));
                                }
                            });
                        } else if nested.path.is_ident("non_negative") {
                            meta.non_negative = true;
                        } else if nested.path.is_ident("min_length") {
                            let value = nested.value()?;
                            let lit: syn::LitInt = value.parse()?;
                            meta.min_length = Some(lit.base10_parse()?);
                        } else if nested.path.is_ident("max_length") {
                            let value = nested.value()?;
                            let lit: syn::LitInt = value.parse()?;
                            meta.max_length = Some(lit.base10_parse()?);
                        } else if nested.path.is_ident("one_of") {
                            let value = nested.value()?;
                            meta.one_of = parse_string_array_expr(
                                value,
                                "one_of must be an array of string literals",
                            )?;
                        } else if nested.path.is_ident("gte_field") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.gte_field = Some(lit.value());
                        } else if nested.path.is_ident("gt_field") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.gt_field = Some(lit.value());
                        } else if nested.path.is_ident("lte_field") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.lte_field = Some(lit.value());
                        } else if nested.path.is_ident("lt_field") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.lt_field = Some(lit.value());
                        } else if nested.path.is_ident("time_offset_datetime") {
                            if !cfg!(feature = "time") {
                                return Err(nested.error("time_offset_datetime requires the graphql-orm time feature"));
                            }
                            if meta.time_offset_datetime {
                                return Err(nested.error("duplicate time_offset_datetime option"));
                            }
                            meta.time_offset_datetime = true;
                        } else if nested.path.is_ident("skip_input") {
                            meta.skip_input = true;
                        } else if nested.path.is_ident("json") {
                            meta.is_json_field = true;
                            meta.filter = false;
                            meta.order = false;
                        } else if nested.path.is_ident("enum_text") {
                            if meta.is_private && meta.filter_option == Some(PredicateExposureOption::Public) {
        return Err(syn::Error::new(
            meta.filter_option_span.unwrap_or_else(|| field.span()),
            "private fields cannot declare filter = \"public\"; use filter = \"repository\" for trusted repository predicates, or replace private with read = false, filter = \"public\"",
        ));
    }
    if meta.is_private && meta.order_option == Some(PredicateExposureOption::Public) {
        return Err(syn::Error::new(
            meta.order_option_span.unwrap_or_else(|| field.span()),
            "private fields cannot declare order = \"public\"; use order = \"repository\" for trusted repository ordering, or replace private with read = false, order = \"public\"",
        ));
    }
    if matches!(
        meta.filter_option,
        Some(PredicateExposureOption::Repository | PredicateExposureOption::Public)
    ) {
        let span = meta.filter_option_span.unwrap_or_else(|| field.span());
        if meta.is_relation || meta.skip_db {
            return Err(syn::Error::new(
                span,
                "filter = \"repository\" and filter = \"public\" require a persisted scalar field",
            ));
        }
        if meta.is_json_field && meta.spatial.is_none() {
            return Err(syn::Error::new(
                span,
                "JSON fields cannot declare filter = \"repository\" or filter = \"public\"",
            ));
        }
        if meta.filterable.is_none() {
            return Err(syn::Error::new(
                span,
                "filter = \"repository\" and filter = \"public\" require #[filterable]",
            ));
        }
    }
    if matches!(
        meta.order_option,
        Some(PredicateExposureOption::Repository | PredicateExposureOption::Public)
    ) {
        let span = meta.order_option_span.unwrap_or_else(|| field.span());
        if meta.is_relation || meta.skip_db {
            return Err(syn::Error::new(
                span,
                "order = \"repository\" and order = \"public\" require a persisted scalar field",
            ));
        }
        if meta.is_json_field || meta.spatial.is_some() {
            return Err(syn::Error::new(
                span,
                "JSON and spatial fields cannot declare order = \"repository\" or order = \"public\"",
            ));
        }
        if !meta.sortable {
            return Err(syn::Error::new(
                span,
                "order = \"repository\" and order = \"public\" require #[sortable]",
            ));
        }
    }

    if meta.enum_text {
                                return Err(nested.error("enum_text may only be declared once per field"));
                            }
                            meta.enum_text = true;
                        } else if nested.path.is_ident("read") {
                            let value = nested.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            meta.read = lit.value;
                        } else if nested.path.is_ident("write") {
                            let value = nested.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            meta.write = lit.value;
                            if !meta.write {
                                meta.skip_input = true;
                            }
                        } else if nested.path.is_ident("filter") {
                            let value = nested.value()?;
                            let lit: syn::Lit = value.parse()?;
                            match lit {
                                syn::Lit::Bool(lit) => {
                                    meta.filter = lit.value;
                                    meta.filter_option = Some(if lit.value {
                                        PredicateExposureOption::Enabled
                                    } else {
                                        PredicateExposureOption::Disabled
                                    });
                                    meta.filter_option_span = Some(lit.span());
                                }
                                syn::Lit::Str(lit) => match lit.value().as_str() {
                                    "public" => {
                                        meta.filter = true;
                                        meta.filter_option = Some(PredicateExposureOption::Public);
                                        meta.filter_option_span = Some(lit.span());
                                    }
                                    "repository" => {
                                        meta.filter = true;
                                        meta.filter_option =
                                            Some(PredicateExposureOption::Repository);
                                        meta.filter_option_span = Some(lit.span());
                                    }
                                    _ => {
                                        return Err(syn::Error::new(
                                            lit.span(),
                                            "filter must be a boolean, \"public\", or \"repository\"",
                                        ));
                                    }
                                },
                                other => {
                                    return Err(syn::Error::new(
                                        other.span(),
                                        "filter must be a boolean, \"public\", or \"repository\"",
                                    ));
                                }
                            }
                        } else if nested.path.is_ident("order") {
                            let value = nested.value()?;
                            let lit: syn::Lit = value.parse()?;
                            match lit {
                                syn::Lit::Bool(lit) => {
                                    meta.order = lit.value;
                                    meta.order_option = Some(if lit.value {
                                        PredicateExposureOption::Enabled
                                    } else {
                                        PredicateExposureOption::Disabled
                                    });
                                    meta.order_option_span = Some(lit.span());
                                }
                                syn::Lit::Str(lit) => match lit.value().as_str() {
                                    "public" => {
                                        meta.order = true;
                                        meta.order_option = Some(PredicateExposureOption::Public);
                                        meta.order_option_span = Some(lit.span());
                                    }
                                    "repository" => {
                                        meta.order = true;
                                        meta.order_option =
                                            Some(PredicateExposureOption::Repository);
                                        meta.order_option_span = Some(lit.span());
                                    }
                                    _ => {
                                        return Err(syn::Error::new(
                                            lit.span(),
                                            "order must be a boolean, \"public\", or \"repository\"",
                                        ));
                                    }
                                },
                                other => {
                                    return Err(syn::Error::new(
                                        other.span(),
                                        "order must be a boolean, \"public\", or \"repository\"",
                                    ));
                                }
                            }
                        } else if nested.path.is_ident("subscribe") {
                            let value = nested.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            meta.subscribe = lit.value;
                        } else if nested.path.is_ident("read_policy") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.read_policy = Some(lit.value());
                        } else if nested.path.is_ident("write_policy") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.write_policy = Some(lit.value());
                        } else if nested.path.is_ident("db_column") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.db_column = Some(lit.value());
                            meta.db_column_span = Some(lit.span());
                        } else if nested.path.is_ident("mssql_type") {
                            if meta.mssql_type.is_some() {
                                return Err(nested.error("mssql_type may only be declared once per field"));
                            }
                            let lit: syn::LitStr = nested.value()?.parse()?;
                            meta.mssql_type = Some(parse_mssql_type(&lit)?);
                        } else if nested.path.is_ident("mssql_money") {
                            if meta.mssql_money {
                                return Err(syn::Error::new(nested.path.span(), "mssql_money may only be declared once per field"));
                            }
                            meta.mssql_money = true;
                        } else if nested.path.is_ident("decimal") {
                            if meta.decimal.is_some() {
                                return Err(syn::Error::new(
                                    nested.path.span(),
                                    "decimal may only be declared once per field",
                                ));
                            }
                            let mut precision = None;
                            let mut scale = None;
                            nested.parse_nested_meta(|decimal_meta| {
                                if decimal_meta.path.is_ident("precision") {
                                    let value = decimal_meta.value()?;
                                    let lit: syn::LitInt = value.parse()?;
                                    precision = Some(lit.base10_parse::<u8>()?);
                                } else if decimal_meta.path.is_ident("scale") {
                                    let value = decimal_meta.value()?;
                                    let lit: syn::LitInt = value.parse()?;
                                    scale = Some(lit.base10_parse::<u8>()?);
                                } else {
                                    return Err(syn::Error::new(
                                        decimal_meta.path.span(),
                                        "unsupported decimal option; expected precision or scale",
                                    ));
                                }
                                Ok(())
                            })?;
                            let precision = precision.ok_or_else(|| {
                                syn::Error::new(nested.path.span(), "decimal requires precision")
                            })?;
                            let scale = scale.ok_or_else(|| {
                                syn::Error::new(nested.path.span(), "decimal requires scale")
                            })?;
                            if precision == 0 || precision > 18 || scale > precision {
                                return Err(syn::Error::new(
                                    nested.path.span(),
                                    "decimal requires 1 <= precision <= 18 and scale <= precision",
                                ));
                            }
                            meta.decimal = Some((precision, scale));
                        } else if nested.path.is_ident("default") {
                            if meta.default.is_some() || meta.suppress_implicit_default {
                                return Err(syn::Error::new(
                                    nested.path.span(),
                                    "default may only be declared once per field",
                                ));
                            }
                            let value = nested.value()?;
                            let lit: syn::Lit = value.parse()?;
                            match lit {
                                syn::Lit::Str(value) => meta.default = Some(value.value()),
                                syn::Lit::Bool(value) if !value.value => {
                                    meta.suppress_implicit_default = true;
                                }
                                _ => {
                                    return Err(syn::Error::new(
                                        lit.span(),
                                        "default must be a SQL string literal or false",
                                    ));
                                }
                            }
                        } else if nested.path.is_ident("timestamp") {
                            if meta.host_managed_timestamp {
                                return Err(nested.error("timestamp may only be declared once per field"));
                            }
                            let value: syn::LitStr = nested.value()?.parse()?;
                            if value.value() != "host" {
                                return Err(syn::Error::new(value.span(), "timestamp must be \"host\""));
                            }
                            meta.host_managed_timestamp = true;
                        } else if nested.path.is_ident("auto_generated") {
                            let value = nested.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            meta.auto_generated = Some(lit.value);
                        } else if nested.path.is_ident("searchable") {
                            let mut search = SearchFieldMetadata {
                                span: nested.path.span(),
                                ..SearchFieldMetadata::default()
                            };
                            nested.parse_nested_meta(|search_meta| {
                                if search_meta.path.is_ident("weight") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let weight = lit.value();
                                    validate_search_weight(&weight, lit.span())?;
                                    search.weight = weight;
                                } else if search_meta.path.is_ident("alias") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    search.alias = Some(lit.value());
                                } else if search_meta.path.is_ident("policy") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    search.policy = Some(lit.value());
                                } else {
                                    return Err(syn::Error::new(
                                        search_meta.path.span(),
                                        "unsupported searchable option; expected weight, alias, or policy",
                                    ));
                                }
                                Ok(())
                            })?;
                            meta.search = Some(search);
                        } else if nested.path.is_ident("search_json") {
                            let mut search_json = SearchJsonPathMetadata {
                                span: nested.path.span(),
                                ..SearchJsonPathMetadata::default()
                            };
                            nested.parse_nested_meta(|search_meta| {
                                if search_meta.path.is_ident("path") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let path = lit.value();
                                    validate_search_json_path(&path, lit.span())?;
                                    search_json.path = path;
                                } else if search_meta.path.is_ident("weight") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let weight = lit.value();
                                    validate_search_weight(&weight, lit.span())?;
                                    search_json.weight = weight;
                                } else if search_meta.path.is_ident("policy") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    search_json.policy = Some(lit.value());
                                } else {
                                    return Err(syn::Error::new(
                                        search_meta.path.span(),
                                        "unsupported search_json option; expected path, weight, or policy",
                                    ));
                                }
                                Ok(())
                            })?;
                            if search_json.path.is_empty() {
                                return Err(syn::Error::new(
                                    nested.path.span(),
                                    "search_json requires path = \"...\"",
                                ));
                            }
                            meta.search_json.push(search_json);
                        } else if nested.path.is_ident("search_relation") {
                            let mut search_relation = SearchRelationMetadata {
                                span: nested.path.span(),
                                ..SearchRelationMetadata::default()
                            };
                            nested.parse_nested_meta(|search_meta| {
                                if search_meta.path.is_ident("fields") {
                                    let value = search_meta.value()?;
                                    search_relation.fields = parse_string_array_expr(
                                        value,
                                        "search_relation fields must be an array of string literals",
                                    )?;
                                } else if search_meta.path.is_ident("weight") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let weight = lit.value();
                                    validate_search_weight(&weight, lit.span())?;
                                    search_relation.weight = weight;
                                } else if search_meta.path.is_ident("max_items") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitInt = value.parse()?;
                                    search_relation.max_items = lit.base10_parse()?;
                                } else if search_meta.path.is_ident("policy") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    search_relation.policy = Some(lit.value());
                                } else if search_meta.path.is_ident("propagate_change") {
                                    let value = search_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let value = lit.value();
                                    if value != "up" {
                                        return Err(syn::Error::new(
                                            lit.span(),
                                            "search_relation propagate_change only supports \"up\"",
                                        ));
                                    }
                                    search_relation.propagate_change = value;
                                } else {
                                    return Err(syn::Error::new(
                                        search_meta.path.span(),
                                        "unsupported search_relation option; expected fields, weight, max_items, policy, or propagate_change",
                                    ));
                                }
                                Ok(())
                            })?;
                            if search_relation.fields.is_empty() {
                                return Err(syn::Error::new(
                                    nested.path.span(),
                                    "search_relation requires fields = [..]",
                                ));
                            }
                            meta.search_relation = Some(search_relation);
                        } else if nested.path.is_ident("spatial") {
                            let mut spatial = SpatialFieldMetadata::default();
                            nested.parse_nested_meta(|spatial_meta| {
                                if spatial_meta.path.is_ident("kind") {
                                    let value = spatial_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let kind = lit.value();
                                    if kind != "geometry" {
                                        return Err(syn::Error::new(
                                            lit.span(),
                                            "unsupported spatial kind; only kind = \"geometry\" is supported",
                                        ));
                                    }
                                    spatial.kind = kind;
                                } else if spatial_meta.path.is_ident("geometry_type") {
                                    let value = spatial_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let geometry_type = lit.value();
                                    validate_spatial_geometry_type(&geometry_type, lit.span())?;
                                    spatial.geometry_type = geometry_type;
                                } else if spatial_meta.path.is_ident("srid") {
                                    let value = spatial_meta.value()?;
                                    let lit: syn::LitInt = value.parse()?;
                                    spatial.srid = lit.base10_parse()?;
                                } else if spatial_meta.path.is_ident("index") {
                                    let value = spatial_meta.value()?;
                                    let lit: syn::LitBool = value.parse()?;
                                    spatial.index = lit.value;
                                } else if spatial_meta.path.is_ident("index_method") {
                                    let value = spatial_meta.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    let method = lit.value();
                                    if method != "gist" {
                                        return Err(syn::Error::new(
                                            lit.span(),
                                            "unsupported spatial index_method; only index_method = \"gist\" is supported",
                                        ));
                                    }
                                    spatial.index_method = method;
                                } else {
                                    return Err(syn::Error::new(
                                        spatial_meta.path.span(),
                                        "unsupported spatial option; expected kind, geometry_type, srid, index, or index_method",
                                    ));
                                }
                                Ok(())
                            })?;
                            meta.spatial = Some(spatial);
                            meta.is_json_field = true;
                            meta.order = false;
                        } else if nested.path.is_ident("sort_normalizer") {
                            let value = nested.value()?;
                            let path: syn::Path = value.parse().map_err(|_| {
                                syn::Error::new(
                                    nested.path.span(),
                                    "sort_normalizer expects a Rust type path implementing SortNormalizer (for example, graphql_orm::graphql::orm::IpAddrSortNormalizer)",
                                )
                            })?;
                            if meta.sort_normalizer.replace(path).is_some() {
                                return Err(nested.error("duplicate sort_normalizer option"));
                            }
                            meta.sort_normalizer_span = Some(nested.path.span());
                        } else if nested.path.is_ident("sort_column") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            if meta.sort_column.replace(lit.value()).is_some() {
                                return Err(nested.error("duplicate sort_column option"));
                            }
                            meta.sort_column_span = Some(lit.span());
                        } else {
                            return Err(nested.error("unsupported field graphql_orm option"));
                        }
                        Ok(())
                    })?;
                    if !saw_option {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "graphql_orm requires at least one field option",
                        ));
                    }
                }
                "backup" => {
                    let mut saw_option = false;
                    attr.parse_nested_meta(|nested| {
                        saw_option = true;
                        let policy = ["include", "exclude", "redact"]
                            .into_iter()
                            .find(|policy| nested.path.is_ident(policy))
                            .ok_or_else(|| {
                                nested.error(
                                    "unsupported backup option; expected include, exclude, or redact",
                                )
                            })?;
                        if meta.backup_policy.replace(policy.to_string()).is_some() {
                            return Err(nested.error("a field takes one backup policy"));
                        }
                        Ok(())
                    })?;
                    if !saw_option {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "backup requires include, exclude, or redact",
                        ));
                    }
                }
                "serde" => {
                    attr.parse_nested_meta(|nested| {
                        if nested.path.is_ident("rename") && nested.input.peek(syn::Token![=]) {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.serde_name = Some(lit.value());
                            Ok(())
                        } else if nested.path.is_ident("rename")
                            && nested.input.peek(syn::token::Paren)
                        {
                            nested.parse_nested_meta(|inner| {
                                if inner.path.is_ident("serialize")
                                    && inner.input.peek(syn::Token![=])
                                {
                                    let value = inner.value()?;
                                    let lit: syn::LitStr = value.parse()?;
                                    meta.serde_serialize_name = Some(lit.value());
                                    Ok(())
                                } else if inner.path.is_ident("deserialize")
                                    && inner.input.peek(syn::Token![=])
                                {
                                    let value = inner.value()?;
                                    let _lit: syn::LitStr = value.parse()?;
                                    Ok(())
                                } else {
                                    meta.serde_unsupported_rename
                                        .get_or_insert(inner.path.span());
                                    skip_foreign_option(&inner)
                                }
                            })
                        } else if nested.path.is_ident("flatten") {
                            meta.serde_flatten.get_or_insert(nested.path.span());
                            skip_foreign_option(&nested)
                        } else {
                            skip_foreign_option(&nested)
                        }
                    })?;
                }
                "primary_key" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[primary_key]"));
                    }
                    meta.is_primary_key = true;
                }
                "filterable" => match &attr.meta {
                    Meta::Path(_) => {
                        meta.filterable = Some("string".to_string());
                        filterable_type_declared = false;
                    }
                    Meta::List(_) => {
                        let mut filter_type = None;
                        attr.parse_nested_meta(|nested| {
                            if nested.path.is_ident("type") {
                                if filter_type.is_some() {
                                    return Err(
                                        nested.error("filterable type may only be declared once")
                                    );
                                }
                                let value = nested.value()?;
                                let lit: syn::LitStr = value.parse()?;
                                filter_type = Some(lit.value());
                                Ok(())
                            } else {
                                Err(nested.error("unsupported filterable option; expected type"))
                            }
                        })?;
                        filterable_type_declared = true;
                        meta.filterable = Some(filter_type.ok_or_else(|| {
                            syn::Error::new_spanned(
                                attr,
                                "expected #[filterable] or #[filterable(type = \"...\")]",
                            )
                        })?);
                    }
                    Meta::NameValue(_) => {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "expected #[filterable] or #[filterable(type = \"...\")]",
                        ));
                    }
                },
                "subscription_filterable" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "expected #[subscription_filterable]",
                        ));
                    }
                    meta.subscription_filterable = true;
                }
                "sortable" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[sortable]"));
                    }
                    meta.sortable = true;
                }
                "unique" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[unique]"));
                    }
                    meta.unique = true;
                }
                "db_column" => {
                    if let Meta::NameValue(nv) = &attr.meta
                        && let syn::Expr::Lit(syn::ExprLit {
                            lit: syn::Lit::Str(lit),
                            ..
                        }) = &nv.value
                    {
                        meta.db_column = Some(lit.value());
                        meta.db_column_span = Some(lit.span());
                    } else {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "expected #[db_column = \"...\"] or #[graphql_orm(db_column = \"...\")]",
                        ));
                    }
                }
                "relation" => {
                    meta.is_relation = true;
                    attr.parse_nested_meta(|nested| {
                        if nested.path.is_ident("target") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.relation_target = Some(lit.value());
                            meta.relation_target_span = Some(lit.span());
                        } else if nested.path.is_ident("from") {
                            let value = nested.value()?;
                            let columns = parse_relation_columns(value)?;
                            if let Some(column) = columns.first() {
                                meta.relation_from = Some(column.clone());
                            }
                            meta.relation_from_fields = Some(columns);
                        } else if nested.path.is_ident("to") {
                            let value = nested.value()?;
                            let columns = parse_relation_columns(value)?;
                            if let Some(column) = columns.first() {
                                meta.relation_to = Some(column.clone());
                            }
                            meta.relation_to_fields = Some(columns);
                        } else if nested.path.is_ident("on_delete") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.relation_on_delete = Some(lit.value());
                        } else if nested.path.is_ident("emit_fk") {
                            let value = nested.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            meta.relation_emit_foreign_key = Some(lit.value);
                        } else if nested.path.is_ident("propagate_change") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.relation_propagate_change = Some(lit.value());
                        } else if nested.path.is_ident("propagate_change_action") {
                            if propagation_action_span.is_some() {
                                return Err(nested.error("duplicate relation propagate_change_action"));
                            }
                            let lit: syn::LitStr = nested.value()?.parse()?;
                            if lit.value() != "updated" {
                                return Err(syn::Error::new(
                                    lit.span(),
                                    "relation propagate_change_action only supports \"updated\"",
                                ));
                            }
                            propagation_action_span = Some(nested.path.span());
                            meta.relation_propagate_as_updated = true;
                        } else if nested.path.is_ident("source_condition") {
                            if meta.relation_source_condition.is_some() {
                                return Err(nested.error("duplicate relation source condition"));
                            }
                            meta.relation_source_condition =
                                Some(parse_relation_condition(nested, "field")?);
                        } else if nested.path.is_ident("target_condition") {
                            if meta.relation_target_condition.is_some() {
                                return Err(nested.error("duplicate relation target condition"));
                            }
                            meta.relation_target_condition =
                                Some(parse_relation_condition(nested, "column")?);
                        } else if nested.path.is_ident("filter") {
                            meta.relation_filter = true;
                        } else if nested.path.is_ident("order_aggregate") {
                            if meta.relation_order_aggregate.is_some() {
                                return Err(nested.error("duplicate relation order_aggregate"));
                            }
                            let mut name = None;
                            let mut aggregate = None;
                            nested.parse_nested_meta(|option| {
                                if option.path.is_ident("name") {
                                    let value = option.value()?;
                                    let literal: syn::LitStr = value.parse()?;
                                    validate_graphql_order_name(&literal.value(), literal.span())?;
                                    name = Some(literal);
                                } else if option.path.is_ident("aggregate") {
                                    let value = option.value()?;
                                    let literal: syn::LitStr = value.parse()?;
                                    let value = literal.value();
                                    if value != "count" {
                                        return Err(syn::Error::new(
                                            literal.span(),
                                            "relation order_aggregate currently supports only aggregate = \"count\"",
                                        ));
                                    }
                                    aggregate = Some(value);
                                } else {
                                    return Err(option.error(
                                        "unsupported relation order_aggregate option; expected name or aggregate",
                                    ));
                                }
                                Ok(())
                            })?;
                            let name = name.ok_or_else(|| {
                                    syn::Error::new(
                                        nested.path.span(),
                                        "relation order_aggregate requires name = \"GraphQLField\"",
                                    )
                                })?;
                            meta.relation_order_aggregate = Some(RelationOrderAggregateMetadata {
                                name: name.value(),
                                name_span: name.span(),
                                aggregate: aggregate.ok_or_else(|| {
                                    syn::Error::new(
                                        nested.path.span(),
                                        "relation order_aggregate requires aggregate = \"count\"",
                                    )
                                })?,
                            });
                        } else if nested.path.is_ident("nested_create") {
                            if meta.relation_nested_create {
                                return Err(nested.error("duplicate nested_create option"));
                            }
                            meta.relation_nested_create = true;
                        } else if nested.path.is_ident("server_only_key") {
                            let span = nested.path.span();
                            let mut from = None;
                            let mut to = None;
                            nested.parse_nested_meta(|option| {
                                let slot = if option.path.is_ident("from") {
                                    &mut from
                                } else if option.path.is_ident("to") {
                                    &mut to
                                } else {
                                    return Err(option.error(
                                        "unsupported server_only_key option; expected from or to",
                                    ));
                                };
                                if slot.is_some() {
                                    return Err(option.error("duplicate server_only_key option"));
                                }
                                let literal: syn::LitStr = option.value()?.parse()?;
                                *slot = Some(literal.value());
                                Ok(())
                            })?;
                            let (Some(from), Some(to)) = (from, to) else {
                                return Err(syn::Error::new(
                                    span,
                                    "server_only_key requires from = \"source_field\" and to = \"target_column\"",
                                ));
                            };
                            meta.relation_server_only_keys.push(RelationServerOnlyKey { from, to, span });
                        } else if nested.path.is_ident("internal_key") {
                            let span = nested.path.span();
                            let mut from = None;
                            let mut to = None;
                            let mut side = None;
                            nested.parse_nested_meta(|option| {
                                if option.path.is_ident("from") {
                                    if from.is_some() {
                                        return Err(option.error("duplicate internal_key option"));
                                    }
                                    let literal: syn::LitStr = option.value()?.parse()?;
                                    from = Some(literal.value());
                                } else if option.path.is_ident("to") {
                                    if to.is_some() {
                                        return Err(option.error("duplicate internal_key option"));
                                    }
                                    let literal: syn::LitStr = option.value()?.parse()?;
                                    to = Some(literal.value());
                                } else if option.path.is_ident("side") {
                                    if side.is_some() {
                                        return Err(option.error("duplicate internal_key option"));
                                    }
                                    let literal: syn::LitStr = option.value()?.parse()?;
                                    let parsed_side = match literal.value().as_str() {
                                        "source" => InternalKeySide::Source,
                                        "target" => InternalKeySide::Target,
                                        "both" => InternalKeySide::Both,
                                        _ => {
                                            return Err(syn::Error::new(
                                                literal.span(),
                                                "unsupported internal_key side; expected \"source\", \"target\" or \"both\"",
                                            ));
                                        }
                                    };
                                    side = Some(parsed_side);
                                } else {
                                    return Err(option.error(
                                        "unsupported internal_key option; expected from, to or side",
                                    ));
                                }
                                Ok(())
                            })?;
                            let (Some(from), Some(to), Some(side)) = (from, to, side) else {
                                return Err(syn::Error::new(
                                    span,
                                    "internal_key requires from = \"source_field\", to = \"target_column\" and side = \"source\" | \"target\" | \"both\"",
                                ));
                            };
                            meta.relation_internal_keys.push(RelationInternalKey {
                                from,
                                to,
                                side,
                                span,
                            });
                        } else if nested.path.is_ident("multiple") {
                            meta.relation_multiple = true;
                        } else {
                            return Err(nested.error("unsupported relation option"));
                        }
                        Ok(())
                    })?;
                }
                "skip_db" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[skip_db]"));
                    }
                    meta.skip_db = true;
                }
                "date_field" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[date_field]"));
                    }
                    meta.is_date_field = true;
                }
                "boolean_field" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[boolean_field]"));
                    }
                    meta.is_boolean_field = true;
                }
                "json_field" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[json_field]"));
                    }
                    meta.is_json_field = true;
                    meta.filter = false;
                    meta.order = false;
                }
                "transform" => {
                    let mut saw_option = false;
                    attr.parse_nested_meta(|nested| {
                        saw_option = true;
                        if nested.path.is_ident("write") {
                            let name = field.ident.as_ref().map(ToString::to_string).unwrap_or_default();
                            return Err(syn::Error::new_spanned(
                                &nested.path,
                                format!("field `{name}`: #[transform(write = ...)] is unsupported with generated entity APIs; use a WriteInputTransform on Database instead. Existing rows were stored untransformed; #[transform(read = ...)] is still supported"),
                            ));
                        } else if nested.path.is_ident("read") {
                            let value = nested.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            meta.transform_read = Some(lit.value());
                        } else {
                            return Err(nested
                                .error("unsupported transform option; expected write or read"));
                        }
                        Ok(())
                    })?;
                    if !saw_option {
                        return Err(syn::Error::new_spanned(
                            attr,
                            "transform requires read = \"...\"",
                        ));
                    }
                }
                "input_only" => {
                    if !matches!(attr.meta, Meta::Path(_)) {
                        return Err(syn::Error::new_spanned(attr, "expected #[input_only]"));
                    }
                    meta.input_only = true;
                }
                "index" | "unique_index" => {
                    return Err(syn::Error::new_spanned(
                        attr,
                        format!(
                            "standalone #[{ident}] is not supported; declare {ident}(...) inside #[graphql_entity(...)] or #[repository_entity(...)]"
                        ),
                    ));
                }
                _ => {}
            }
        }
    }

    if meta.is_private && meta.filter_option == Some(PredicateExposureOption::Public) {
        return Err(syn::Error::new(
            meta.filter_option_span.unwrap_or_else(|| field.span()),
            "private fields cannot declare filter = \"public\"; use filter = \"repository\" for trusted repository predicates, or replace private with read = false, filter = \"public\"",
        ));
    }
    if meta.is_private && meta.order_option == Some(PredicateExposureOption::Public) {
        return Err(syn::Error::new(
            meta.order_option_span.unwrap_or_else(|| field.span()),
            "private fields cannot declare order = \"public\"; use order = \"repository\" for trusted repository ordering, or replace private with read = false, order = \"public\"",
        ));
    }
    if matches!(
        meta.filter_option,
        Some(PredicateExposureOption::Repository | PredicateExposureOption::Public)
    ) {
        let span = meta.filter_option_span.unwrap_or_else(|| field.span());
        if meta.is_relation || meta.skip_db {
            return Err(syn::Error::new(
                span,
                "filter = \"repository\" and filter = \"public\" require a persisted scalar field",
            ));
        }
        if meta.is_json_field && meta.spatial.is_none() {
            return Err(syn::Error::new(
                span,
                "JSON fields cannot declare filter = \"repository\" or filter = \"public\"",
            ));
        }
        if meta.filterable.is_none() {
            return Err(syn::Error::new(
                span,
                "filter = \"repository\" and filter = \"public\" require #[filterable]",
            ));
        }
    }
    if matches!(
        meta.order_option,
        Some(PredicateExposureOption::Repository | PredicateExposureOption::Public)
    ) {
        let span = meta.order_option_span.unwrap_or_else(|| field.span());
        if meta.is_relation || meta.skip_db {
            return Err(syn::Error::new(
                span,
                "order = \"repository\" and order = \"public\" require a persisted scalar field",
            ));
        }
        if meta.is_json_field || meta.spatial.is_some() {
            return Err(syn::Error::new(
                span,
                "JSON and spatial fields cannot declare order = \"repository\" or order = \"public\"",
            ));
        }
        if !meta.sortable {
            return Err(syn::Error::new(
                span,
                "order = \"repository\" and order = \"public\" require #[sortable]",
            ));
        }
    }

    if meta.enum_text {
        super::enum_text::validate(field, &meta, filterable_type_declared)?;
        if meta.filterable.is_some() {
            meta.filterable = Some("enum".to_owned());
        }
    } else if meta.filter && meta.filterable.as_deref() == Some("enum") {
        return Err(syn::Error::new_spanned(
            field,
            "filterable(type = \"enum\") requires #[graphql_orm(enum_text)]",
        ));
    }
    if meta.sort_column.is_some() && meta.sort_normalizer.is_none() {
        return Err(syn::Error::new(
            meta.sort_column_span.unwrap_or_else(|| field.span()),
            "sort_column requires sort_normalizer = <Path> on the same field",
        ));
    }
    if meta.description.is_none() {
        meta.description = semantic_doc_description(&field.attrs)?.or_else(|| {
            field
                .ident
                .as_ref()
                .map(|ident| humanize_identifier(&ident.to_string()))
        });
    }
    if meta.sensitive {
        if meta
            .classification
            .as_deref()
            .is_some_and(|value| value != "secret")
        {
            return Err(syn::Error::new_spanned(
                field,
                "sensitive fields cannot declare a classification below secret",
            ));
        }
        meta.classification = Some("secret".to_owned());
        meta.non_exportable = true;
    }

    let field_type = option_inner_type(&field.ty).unwrap_or(&field.ty);
    if !cfg!(feature = "chrono")
        && !meta.skip_db
        && !meta.is_relation
        && !meta.is_json_field
        && chrono_temporal_type(field_type).is_some()
        && !meta.mssql_type.as_deref().is_some_and(is_mssql_string_type)
    {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "persisted chrono fields require the graphql-orm chrono feature",
        ));
    }
    if meta.time_offset_datetime
        && (!type_path_last_ident(field_type).is_some_and(|name| name == "OffsetDateTime")
            || meta.skip_db
            || meta.is_relation
            || meta.is_date_field
            || meta.is_json_field
            || meta.is_boolean_field
            || meta.spatial.is_some()
            || meta.decimal.is_some()
            || meta.mssql_money
            || meta.mssql_type.is_some())
    {
        return Err(syn::Error::new_spanned(
            field,
            "time_offset_datetime requires a persisted time::OffsetDateTime or Option<time::OffsetDateTime> without another storage mapping",
        ));
    }
    if let Some(sql_type) = &meta.mssql_type {
        let field_kind = type_path_last_ident(field_type).map(|name| name.to_string());
        let is_string_storage = is_mssql_string_type(sql_type);
        let compatible = is_string_storage
            || matches!(
                field_kind.as_deref(),
                Some(
                    "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
                )
            );
        if !compatible
            || meta.skip_db
            || meta.is_relation
            || meta.is_boolean_field
            || meta.is_json_field
            || (!is_string_storage && is_temporal_annotation(&meta))
            || meta.spatial.is_some()
        {
            return Err(syn::Error::new_spanned(
                field,
                "mssql_type requires a persisted String for text or temporal columns, or an integer for TINYINT/SMALLINT/INT/BIGINT",
            ));
        }
    }
    let is_decimal = type_path_last_ident(field_type).is_some_and(|ident| ident == "Decimal");
    if meta.mssql_money {
        if !is_decimal {
            return Err(syn::Error::new_spanned(
                field,
                "mssql_money requires rust_decimal::Decimal or Option<rust_decimal::Decimal>",
            ));
        }
        if meta.decimal.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "mssql_money cannot be combined with decimal metadata",
            ));
        }
        meta.decimal = Some((19, 4));
    }
    if is_decimal && meta.decimal.is_none() {
        return Err(syn::Error::new_spanned(
            field,
            "rust_decimal::Decimal fields require #[graphql_orm(decimal(precision = P, scale = S))]",
        ));
    }
    if !is_decimal && meta.decimal.is_some() {
        return Err(syn::Error::new_spanned(
            field,
            "decimal metadata is only valid on rust_decimal::Decimal fields",
        ));
    }

    if let Some(span) = propagation_action_span
        && meta.relation_propagate_change.as_deref() != Some("up")
    {
        return Err(syn::Error::new(
            span,
            "relation propagate_change_action requires propagate_change = \"up\"",
        ));
    }

    Ok(meta)
}

/// Host-only contracts use the same input eligibility and Rust input types as
/// the generated resolvers. They do not create GraphQL fields or descriptions.
pub(super) fn generated_hidden_input_members(
    struct_name: &syn::Ident,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    entity_meta: &EntityMetadata,
    entity_classification: &str,
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
) -> syn::Result<Vec<proc_macro2::TokenStream>> {
    let keys = crate::operations::collect_primary_key_fields(
        struct_name,
        fields,
        graphql_rename_fields,
        serde_rename_all,
    )
    .unwrap_or_default();
    // Mirrors the operations derive: composite keys written through generated
    // creates (append-only or `mutation_shapes`) are always host-supplied.
    let auto_generated_pk = !(keys.len() > 1
        && (entity_meta.append_only || entity_meta.mutation_shapes.is_some()))
        && keys
            .first()
            .is_some_and(|key| key.meta.auto_generated.unwrap_or(key.rust_name == "id"));
    let mut members = Vec::new();
    for expression in &entity_meta.order_expressions {
        let input = format!("{struct_name}OrderByInput");
        let name = &expression.name;
        members.push(quote! {
            ::graphql_orm::graphql::orm::GraphqlGeneratedInputMember {
                kind: ::graphql_orm::graphql::orm::GraphqlGeneratedInputKind::OrderBy,
                input_type: ::std::string::String::from(#input),
                field_name: ::std::string::String::from(#name),
                type_ref: ::graphql_orm::graphql::orm::GraphqlSemanticTypeRef::named(
                    "OrderDirection", ::graphql_orm::graphql::orm::GraphqlSemanticTypeKind::Enum, true,
                ),
                required: false,
            }
        });
    }
    for field in fields {
        let meta = parse_field_metadata(field)?;
        if meta.is_relation {
            if meta.graphql_readable()
                && let Some(order) = &meta.relation_order_aggregate
            {
                let input = format!("{struct_name}OrderByInput");
                let name = &order.name;
                members.push(quote! {
                    ::graphql_orm::graphql::orm::GraphqlGeneratedInputMember {
                        kind: ::graphql_orm::graphql::orm::GraphqlGeneratedInputKind::OrderBy,
                        input_type: ::std::string::String::from(#input),
                        field_name: ::std::string::String::from(#name),
                        type_ref: ::graphql_orm::graphql::orm::GraphqlSemanticTypeRef::named(
                            "OrderDirection", ::graphql_orm::graphql::orm::GraphqlSemanticTypeKind::Enum, true,
                        ),
                        required: false,
                    }
                });
            }
            continue;
        }
        if meta.skip_db {
            continue;
        }
        let hidden = !meta.graphql_readable()
            || meta.non_exportable
            || meta
                .classification
                .as_deref()
                .unwrap_or(entity_classification)
                == "secret";
        if !hidden {
            continue;
        }
        // This helper receives the named fields validated by the entity derive.
        let rust_name = field.ident.as_ref().expect("named fields").to_string();
        let name = graphql_field_name(&meta, &rust_name, graphql_rename_fields, serde_rename_all);
        let mut append = |kind: &str, input: String, ty: proc_macro2::TokenStream| {
            let parser = if meta.enum_text && kind != "Where" {
                quote! { __parse_graphql_enum_type }
            } else {
                quote! { parse_graphql_type }
            };
            let kind = syn::Ident::new(kind, field.span());
            members.push(quote! {
                ::graphql_orm::graphql::orm::GraphqlGeneratedInputMember {
                    kind: ::graphql_orm::graphql::orm::GraphqlGeneratedInputKind::#kind,
                    input_type: ::std::string::String::from(#input),
                    field_name: ::std::string::String::from(#name),
                    type_ref: ::graphql_orm::graphql::orm::#parser(
                        &<#ty as ::graphql_orm::async_graphql::InputType>::qualified_type_name(),
                    ).expect("generated input member has a valid GraphQL type"),
                    required: <#ty as ::graphql_orm::async_graphql::InputType>::qualified_type_name().ends_with('!'),
                }
            });
        };
        let write_type = graphql_write_input_type(&field.ty, &meta);
        if crate::operations::create_input_visibility(&meta, &rust_name, auto_generated_pk) {
            append(
                "Create",
                format!("Create{struct_name}Input"),
                quote! { #write_type },
            );
        }
        if !meta.is_primary_key
            && !meta.timestamp_behavior(&rust_name).exclude_input
            && meta.write
            && (!meta.skip_input || meta.input_only)
        {
            append(
                "Update",
                format!("Update{struct_name}Input"),
                quote! { ::core::option::Option<#write_type> },
            );
        }
        if meta.filter_exposure().is_public()
            && let Some(kind) = meta.filterable.as_deref()
        {
            let filter = if meta.enum_text {
                super::enum_text::filter_type(&field.ty)
            } else {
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
                quote! { ::graphql_orm::graphql::filters::#helper }
            };
            append(
                "Where",
                format!("{struct_name}WhereInput"),
                quote! { ::core::option::Option<#filter> },
            );
        }
        if meta.order_exposure().is_public() {
            append(
                "OrderBy",
                format!("{struct_name}OrderByInput"),
                quote! { ::core::option::Option<::graphql_orm::graphql::orm::OrderDirection> },
            );
        }
        let is_key = keys.iter().any(|key| key.rust_name == rust_name);
        if keys.len() > 1 && is_key {
            let ty = &field.ty;
            append("Key", format!("{struct_name}KeyInput"), quote! { #ty });
        }
        if entity_meta.keyset.is_some()
            && meta.graphql_readable()
            && !meta.graphql_skip
            && meta.transform_read.is_none()
            && (is_key || meta.order_exposure().is_public())
            && crate::operations::runtime_keyset_value(&field.ty, &meta).is_some()
        {
            append(
                "KeysetOrderBy",
                format!("{struct_name}KeysetOrderByInput"),
                quote! { ::core::option::Option<::graphql_orm::graphql::orm::OrderDirection> },
            );
        }
    }
    Ok(members)
}

pub(crate) fn graphql_write_input_type(field_type: &syn::Type, meta: &FieldMetadata) -> syn::Type {
    if meta.is_json_field || meta.spatial.is_some() {
        if let Some(inner) = option_inner_type(field_type) {
            syn::parse_quote! { ::core::option::Option<::graphql_orm::async_graphql::Json<#inner>> }
        } else {
            syn::parse_quote! { ::graphql_orm::async_graphql::Json<#field_type> }
        }
    } else {
        field_type.clone()
    }
}

pub(super) fn validate_host_timestamp(
    field: &Field,
    writable_derive: bool,
    inferred_primary_key: bool,
) -> syn::Result<()> {
    let meta = parse_field_metadata(field)?;
    if !meta.host_managed_timestamp {
        return Ok(());
    }
    let invalid = |message| syn::Error::new_spanned(field, message);
    if !writable_derive {
        return Err(invalid(
            "timestamp = \"host\" requires GraphQLEntity or RepositoryEntity",
        ));
    }
    let rust_name = field
        .ident
        .as_ref()
        // This check only receives fields from syn::Fields::Named.
        .expect("named fields validated")
        .to_string();
    let column = meta.db_column.as_deref().unwrap_or(&rust_name);
    if !matches!(rust_name.as_str(), "created_at" | "updated_at")
        && !matches!(column, "created_at" | "updated_at")
    {
        return Err(invalid(
            "host timestamp requires a created_at or updated_at Rust field or physical column",
        ));
    }
    let ty = option_inner_type(&field.ty).unwrap_or(&field.ty);
    if !type_path_last_ident(ty).is_some_and(|ident| ident == "i64" || ident == "String")
        || meta.is_date_field
        || meta.is_boolean_field
        || meta.is_json_field
    {
        return Err(invalid(
            "host timestamp requires an ordinary i64 or String field (optionals allowed)",
        ));
    }
    if meta.is_relation
        || meta.skip_db
        || meta.is_primary_key
        || inferred_primary_key
        || meta.is_version
        || meta.auto_generated == Some(true)
    {
        return Err(invalid(
            "host timestamp cannot be a relation, skipped database field, primary key, version, or generated field",
        ));
    }
    Ok(())
}

pub(crate) fn validate_host_timestamp_fields(
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    repository: bool,
) -> syn::Result<()> {
    let mut explicit_primary_key = false;
    for field in fields {
        if parse_field_metadata(field)?.is_primary_key {
            explicit_primary_key = true;
            break;
        }
    }
    for field in fields {
        let inferred_primary_key =
            !explicit_primary_key && field.ident.as_ref().is_some_and(|ident| ident == "id");
        validate_host_timestamp(field, repository, inferred_primary_key)?;
    }
    Ok(())
}

pub(crate) fn collect_parsed_fields<'a>(
    fields: impl IntoIterator<Item = &'a Field>,
) -> syn::Result<Vec<ParsedField>> {
    fields
        .into_iter()
        .map(|field| {
            Ok(ParsedField {
                field: field.clone(),
                meta: parse_field_metadata(field)?,
            })
        })
        .collect()
}
