use super::helpers::{rust_ident_from_graphql_name, spatial_geometry_type_tokens};
use super::metadata::FieldMetadata;
use super::sql_types::{
    decimal_definition_tokens, is_option_type, option_inner_type, type_path_last_ident,
};
use crate::backend::BackendKind;
use quote::quote;

// ============================================================================
// Filter Field Generation
// ============================================================================

/// One filter implementation supplies both public and host-only contracts.
pub(super) fn semantic_filter_type(
    field: &syn::Field,
    meta: &FieldMetadata,
    kind: &str,
) -> syn::Result<proc_macro2::TokenStream> {
    if meta.enum_text {
        return Ok(super::enum_text::filter_type(&field.ty));
    }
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
    let helper = syn::Ident::new(helper, syn::spanned::Spanned::span(field));
    Ok(quote! { ::graphql_orm::graphql::filters::#helper })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn generate_filter_field(
    backend: BackendKind,
    struct_name: &syn::Ident,
    field_name: &syn::Ident,
    field_type: &syn::Type,
    graphql_name: &str,
    public_graphql: bool,
    db_col: &proc_macro2::TokenStream,
    filter_type: &str,
    field_meta: &FieldMetadata,
    exact_string_filters: bool,
    mssql_bin2_unicode: bool,
) -> syn::Result<(
    proc_macro2::TokenStream,
    proc_macro2::TokenStream,
    proc_macro2::TokenStream,
    proc_macro2::TokenStream,
    proc_macro2::TokenStream,
)> {
    let filter_field_name = rust_ident_from_graphql_name(graphql_name, field_name.span())?;
    let graphql_attr = if public_graphql {
        quote! { #[graphql(name = #graphql_name)] }
    } else {
        quote! { #[graphql(skip)] }
    };
    let backend_expr = match backend {
        BackendKind::Sqlite => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Sqlite },
        BackendKind::Postgres => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Postgres },
        BackendKind::Mssql => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Mssql },
    };
    let is_empty_check = quote! {
        if self.#filter_field_name.is_some() {
            return false;
        }
    };
    let no_spatial_check = quote! {};

    match filter_type {
        "decimal" => {
            let Some(_) = field_meta.decimal else {
                return Err(syn::Error::new(
                    field_name.span(),
                    "filterable(type = \"decimal\") requires decimal metadata",
                ));
            };
            let definition = decimal_definition_tokens(field_meta);
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::DecimalFilter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    let definition = #definition;
                    for (value, operator) in [
                        (f.eq, "="),
                        (f.ne, "!="),
                        (f.lt, "<"),
                        (f.lte, "<="),
                        (f.gt, ">"),
                        (f.gte, ">="),
                    ] {
                        if let ::core::option::Option::Some(value) = value {
                            match ::graphql_orm::graphql::orm::DecimalValue::new(value, definition) {
                                ::core::result::Result::Ok(value) => {
                                    let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                                    conditions.push(::std::format!("{} {} {}", #db_col, operator, placeholder));
                                    values.push(::graphql_orm::graphql::orm::SqlValue::Decimal(value));
                                }
                                ::core::result::Result::Err(_) => conditions.push("1 = 0".to_owned()),
                            }
                        }
                    }
                    if let ::core::option::Option::Some(is_null) = f.is_null {
                        conditions.push(::std::format!(
                            "{} IS {}NULL",
                            #db_col,
                            if is_null { "" } else { "NOT " }
                        ));
                    }
                }
            };
            Ok((input, sql, quote! {}, is_empty_check, no_spatial_check))
        }
        "spatial" => {
            let Some(spatial) = &field_meta.spatial else {
                return Err(syn::Error::new(
                    field_name.span(),
                    "filterable(type = \"spatial\") requires #[graphql_orm(spatial(...))]",
                ));
            };
            let srid = spatial.srid;
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::SpatialFilter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    if #struct_name::__gom_supports_native_spatial_predicates() {
                        if let ::core::option::Option::Some(ref v) = f.equals {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Equals,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                        if let ::core::option::Option::Some(ref v) = f.disjoint {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Disjoint,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                        if let ::core::option::Option::Some(ref v) = f.intersects {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Intersects,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                        if let ::core::option::Option::Some(ref v) = f.touches {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Touches,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                        if let ::core::option::Option::Some(ref v) = f.crosses {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Crosses,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                        if let ::core::option::Option::Some(ref v) = f.within {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Within,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                        if let ::core::option::Option::Some(ref v) = f.contains {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Contains,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                        if let ::core::option::Option::Some(ref v) = f.overlaps {
                            let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                            let geometry = #struct_name::__gom_spatial_geojson_expr(&placeholder, #srid);
                            conditions.push(#struct_name::__gom_spatial_predicate(
                                ::graphql_orm::graphql::orm::SpatialPredicate::Overlaps,
                                #db_col,
                                &geometry,
                            ));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Json(v.0.clone()));
                        }
                    }
                    if let ::core::option::Option::Some(is_null) = f.is_null {
                        if is_null {
                            conditions.push(::std::format!("{} IS NULL", #db_col));
                        } else {
                            conditions.push(::std::format!("{} IS NOT NULL", #db_col));
                        }
                    }
                }
            };
            let value_expr = if is_option_type(field_type) {
                quote! { entity.#field_name.as_ref() }
            } else {
                quote! { ::core::option::Option::Some(&entity.#field_name) }
            };
            let geometry_type =
                spatial_geometry_type_tokens(&spatial.geometry_type, field_name.span())?;
            let entity_match = if backend == BackendKind::Sqlite {
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        if !::graphql_orm::graphql::orm::spatial::spatial_filter_matches_value(
                            #value_expr,
                            f,
                            ::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid),
                        )? {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }
            } else {
                quote! {}
            };
            let contains_spatial_check = quote! {
                if self.#filter_field_name.is_some() {
                    return true;
                }
            };
            Ok((
                input,
                sql,
                entity_match,
                is_empty_check,
                contains_spatial_check,
            ))
        }
        "bytes" => {
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::BytesFilter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    if let ::core::option::Option::Some(ref value) = f.eq {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} = {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Bytes(value.clone()));
                    }
                    if let ::core::option::Option::Some(ref value) = f.ne {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} != {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Bytes(value.clone()));
                    }
                    for (list, negated) in [(&f.in_list, false), (&f.not_in, true)] {
                        if let ::core::option::Option::Some(list) = list {
                            if list.is_empty() && !negated {
                                conditions.push("1 = 0".to_owned());
                            } else if !list.is_empty() {
                                let base = values.len() + 1;
                                let placeholders = (0..list.len())
                                    .map(|offset| #struct_name::__gom_placeholder(base + offset))
                                    .collect::<::std::vec::Vec<_>>();
                                conditions.push(::std::format!(
                                    "{} {}IN ({})",
                                    #db_col,
                                    if negated { "NOT " } else { "" },
                                    placeholders.join(", ")
                                ));
                                values.extend(list.iter().cloned().map(
                                    ::graphql_orm::graphql::orm::SqlValue::Bytes
                                ));
                            }
                        }
                    }
                    if let ::core::option::Option::Some(is_null) = f.is_null {
                        conditions.push(::std::format!(
                            "{} IS {}NULL",
                            #db_col,
                            if is_null { "" } else { "NOT " }
                        ));
                    }
                }
            };
            let entity_match = if is_option_type(field_type) {
                quote! {
                    if let ::core::option::Option::Some(ref filter) = self.#filter_field_name {
                        let value = entity.#field_name.as_ref();
                        if filter.eq.as_ref().is_some_and(|expected| value != ::core::option::Option::Some(expected))
                            || filter.ne.as_ref().is_some_and(|expected| value == ::core::option::Option::Some(expected))
                            || filter.in_list.as_ref().is_some_and(|list| value.is_none_or(|value| !list.contains(value)))
                            || filter.not_in.as_ref().is_some_and(|list| value.is_some_and(|value| list.contains(value)))
                            || filter.is_null.is_some_and(|expected| expected != value.is_none())
                        {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }
            } else {
                quote! {
                    if let ::core::option::Option::Some(ref filter) = self.#filter_field_name {
                        let value = &entity.#field_name;
                        if filter.eq.as_ref().is_some_and(|expected| value != expected)
                            || filter.ne.as_ref().is_some_and(|expected| value == expected)
                            || filter.in_list.as_ref().is_some_and(|list| !list.contains(value))
                            || filter.not_in.as_ref().is_some_and(|list| list.contains(value))
                            || filter.is_null == ::core::option::Option::Some(true)
                        {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        "string" => {
            let sql_type = field_meta.mssql_type.as_deref().unwrap_or("");
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::StringFilter>,
            };
            let render_call = if mssql_bin2_unicode {
                quote! {
                    ::graphql_orm::graphql::orm::__gom_render_bin2_mssql_string_filter(
                        f, #backend_expr, #db_col, &mut conditions, &mut values,
                    );
                }
            } else if backend == BackendKind::Mssql && exact_string_filters {
                quote! {
                    ::graphql_orm::graphql::orm::__gom_render_exact_mssql_string_filter(
                        f, #backend_expr, #db_col, &mut conditions, &mut values,
                    );
                }
            } else {
                quote! {
                    ::graphql_orm::graphql::orm::__gom_render_string_filter(
                        f, #backend_expr, #db_col, #sql_type, &mut conditions, &mut values,
                    );
                }
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    #render_call
                }
            };
            let value_expr = if is_option_type(field_type) {
                quote! { entity.#field_name.as_deref() }
            } else {
                quote! { ::core::option::Option::Some(entity.#field_name.as_str()) }
            };
            let entity_match = if backend == BackendKind::Sqlite {
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        if !::graphql_orm::graphql::orm::in_memory_filters::string_filter_matches(#value_expr, f) {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }
            } else {
                // Native backends do not use the SQLite residual matcher, but
                // explicit empty inclusion is always a definite non-match.
                quote! {
                    if self.#filter_field_name.as_ref().is_some_and(|filter|
                        filter.in_list.as_ref().is_some_and(::std::vec::Vec::is_empty)) {
                        return ::core::result::Result::Ok(::core::option::Option::Some(false));
                    }
                }
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        "enum" => {
            let filter = super::enum_text::filter_type(field_type);
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<#filter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    ::graphql_orm::graphql::orm::__gom_render_enum_text_filter(
                        f, #backend_expr, #db_col, #mssql_bin2_unicode, &mut conditions, &mut values,
                    );
                }
            };
            let value_expr = if is_option_type(field_type) {
                quote! { entity.#field_name }
            } else {
                quote! { ::core::option::Option::Some(entity.#field_name) }
            };
            let entity_match = if backend == BackendKind::Sqlite {
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        match f.__matches(#value_expr) {
                            ::core::option::Option::Some(true) => {},
                            ::core::option::Option::Some(false) => return ::core::result::Result::Ok(::core::option::Option::Some(false)),
                            ::core::option::Option::None => _gom_unknown = true,
                        }
                    }
                }
            } else {
                // Native backends do not use the SQLite residual matcher, but
                // explicit empty inclusion is always a definite non-match.
                quote! {
                    if self.#filter_field_name.as_ref().is_some_and(|filter|
                        filter.in_list.as_ref().is_some_and(::std::vec::Vec::is_empty)) {
                        return ::core::result::Result::Ok(::core::option::Option::Some(false));
                    }
                }
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        "number" => {
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::IntFilter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    ::graphql_orm::graphql::orm::__gom_render_number_filter(
                        f, #backend_expr, #db_col, &mut conditions, &mut values,
                    );
                }
            };
            let value_expr = if is_option_type(field_type) {
                quote! { entity.#field_name.map(|value| value as i64) }
            } else {
                quote! { ::core::option::Option::Some(entity.#field_name as i64) }
            };
            let entity_match = if backend == BackendKind::Sqlite {
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        if !::graphql_orm::graphql::orm::in_memory_filters::int_filter_matches(#value_expr, f) {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }
            } else {
                // Native backends do not use the SQLite residual matcher, but
                // explicit empty inclusion is always a definite non-match.
                quote! {
                    if self.#filter_field_name.as_ref().is_some_and(|filter|
                        filter.in_list.as_ref().is_some_and(::std::vec::Vec::is_empty)) {
                        return ::core::result::Result::Ok(::core::option::Option::Some(false));
                    }
                }
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        "int64" => {
            let inner = option_inner_type(field_type).unwrap_or(field_type);
            if !type_path_last_ident(inner).is_some_and(|name| name == "i64") {
                return Err(syn::Error::new_spanned(
                    field_type,
                    "int64 filter requires i64 or Option<i64>",
                ));
            }
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::Int64Filter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    if let ::core::option::Option::Some(v) = f.eq {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} = {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Int(v));
                    }
                    if let ::core::option::Option::Some(v) = f.ne {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} != {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Int(v));
                    }
                    if let ::core::option::Option::Some(v) = f.lt {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} < {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Int(v));
                    }
                    if let ::core::option::Option::Some(v) = f.lte {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} <= {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Int(v));
                    }
                    if let ::core::option::Option::Some(v) = f.gt {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} > {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Int(v));
                    }
                    if let ::core::option::Option::Some(v) = f.gte {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} >= {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Int(v));
                    }
                    if let ::core::option::Option::Some(ref list) = f.in_list {
                        if list.is_empty() {
                            conditions.push("1 = 0".to_owned());
                        } else {
                            let base_index = values.len() + 1;
                            let placeholders: ::std::vec::Vec<::std::string::String> = (0..list.len())
                                .map(|offset| #struct_name::__gom_placeholder(base_index + offset))
                                .collect();
                            conditions.push(::std::format!("{} IN ({})", #db_col, placeholders.join(", ")));
                            for v in list {
                                values.push(::graphql_orm::graphql::orm::SqlValue::Int(*v));
                            }
                        }
                    }
                    if let ::core::option::Option::Some(ref list) = f.not_in {
                        if !list.is_empty() {
                            let base_index = values.len() + 1;
                            let placeholders: ::std::vec::Vec<::std::string::String> = (0..list.len())
                                .map(|offset| #struct_name::__gom_placeholder(base_index + offset))
                                .collect();
                            conditions.push(::std::format!("{} NOT IN ({})", #db_col, placeholders.join(", ")));
                            for v in list {
                                values.push(::graphql_orm::graphql::orm::SqlValue::Int(*v));
                            }
                        }
                    }
                    // IsNull / IsNotNull
                    if let ::core::option::Option::Some(is_null) = f.is_null {
                        if is_null {
                            conditions.push(::std::format!("{} IS NULL", #db_col));
                        } else {
                            conditions.push(::std::format!("{} IS NOT NULL", #db_col));
                        }
                    }
                }
            };
            let value_expr = if is_option_type(field_type) {
                quote! { entity.#field_name }
            } else {
                quote! { ::core::option::Option::Some(entity.#field_name) }
            };
            let entity_match = if backend == BackendKind::Sqlite {
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        f.validate()?;
                        match ::graphql_orm::graphql::orm::in_memory_filters::int64_filter_matches(#value_expr, f) {
                            ::core::option::Option::Some(true) => {},
                            ::core::option::Option::Some(false) => return ::core::result::Result::Ok(::core::option::Option::Some(false)),
                            ::core::option::Option::None => _gom_unknown = true,
                        }
                    }
                }
            } else {
                // Native backends do not use the SQLite residual matcher, but
                // explicit empty inclusion is always a definite non-match.
                quote! {
                    if self.#filter_field_name.as_ref().is_some_and(|filter|
                        filter.in_list.as_ref().is_some_and(::std::vec::Vec::is_empty)) {
                        return ::core::result::Result::Ok(::core::option::Option::Some(false));
                    }
                }
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        "uuid" => {
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::UuidFilter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    if let ::core::option::Option::Some(v) = f.eq {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} = {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(v));
                    }
                    if let ::core::option::Option::Some(v) = f.ne {
                        let placeholder = #struct_name::__gom_placeholder(values.len() + 1);
                        conditions.push(::std::format!("{} != {}", #db_col, placeholder));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(v));
                    }
                    if let ::core::option::Option::Some(ref list) = f.in_list {
                        if list.is_empty() {
                            conditions.push("1 = 0".to_owned());
                        } else {
                            let base_index = values.len() + 1;
                            let placeholders: ::std::vec::Vec<::std::string::String> = (0..list.len())
                                .map(|offset| #struct_name::__gom_placeholder(base_index + offset))
                                .collect();
                            conditions.push(::std::format!("{} IN ({})", #db_col, placeholders.join(", ")));
                            for v in list {
                                values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(*v));
                            }
                        }
                    }
                    if let ::core::option::Option::Some(ref list) = f.not_in {
                        if !list.is_empty() {
                            let base_index = values.len() + 1;
                            let placeholders: ::std::vec::Vec<::std::string::String> = (0..list.len())
                                .map(|offset| #struct_name::__gom_placeholder(base_index + offset))
                                .collect();
                            conditions.push(::std::format!("{} NOT IN ({})", #db_col, placeholders.join(", ")));
                            for v in list {
                                values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(*v));
                            }
                        }
                    }
                    if let ::core::option::Option::Some(is_null) = f.is_null {
                        if is_null {
                            conditions.push(::std::format!("{} IS NULL", #db_col));
                        } else {
                            conditions.push(::std::format!("{} IS NOT NULL", #db_col));
                        }
                    }
                }
            };
            let value_expr = if is_option_type(field_type) {
                quote! { entity.#field_name }
            } else {
                quote! { ::core::option::Option::Some(entity.#field_name) }
            };
            let entity_match = if backend == BackendKind::Sqlite {
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        if !::graphql_orm::graphql::orm::in_memory_filters::uuid_filter_matches(#value_expr, f) {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }
            } else {
                // Native backends do not use the SQLite residual matcher, but
                // explicit empty inclusion is always a definite non-match.
                quote! {
                    if self.#filter_field_name.as_ref().is_some_and(|filter|
                        filter.in_list.as_ref().is_some_and(::std::vec::Vec::is_empty)) {
                        return ::core::result::Result::Ok(::core::option::Option::Some(false));
                    }
                }
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        "boolean" | "bool" => {
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::BoolFilter>,
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    ::graphql_orm::graphql::orm::__gom_render_boolean_filter(
                        f, #backend_expr, #db_col, &mut conditions, &mut values,
                    );
                }
            };
            let value_expr = if is_option_type(field_type) {
                quote! { entity.#field_name }
            } else {
                quote! { ::core::option::Option::Some(entity.#field_name) }
            };
            let entity_match = if backend == BackendKind::Sqlite {
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        if !::graphql_orm::graphql::orm::in_memory_filters::bool_filter_matches(#value_expr, f) {
                            return ::core::result::Result::Ok(::core::option::Option::Some(false));
                        }
                    }
                }
            } else {
                quote! {}
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        "date" => {
            let input = quote! {
                #graphql_attr
                pub #filter_field_name: ::core::option::Option<::graphql_orm::graphql::filters::DateFilter>,
            };
            let render = if backend == BackendKind::Postgres && field_meta.time_offset_datetime {
                quote! {
                    f.render_postgres_offset_datetime_sql(
                        #db_col, values.len() + 1, !_gom_spatial_prefilter,
                    )
                }
            } else {
                quote! {
                    if _gom_spatial_prefilter {
                        f.render_sql_prefilter(#backend_expr, #db_col, values.len() + 1)
                    } else {
                        f.render_sql(#backend_expr, #db_col, values.len() + 1)
                    }
                }
            };
            let sql = quote! {
                if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                    match #render {
                        ::core::result::Result::Ok((date_conditions, date_values)) => {
                            conditions.extend(date_conditions);
                            values.extend(date_values);
                        }
                        ::core::result::Result::Err(_) => {
                            // Direct rendering remains fail-closed. Query execution
                            // reports the validation error through DatabaseFilter::validate.
                            conditions.push("1 = 0".to_owned());
                        }
                    }
                }
            };
            let entity_match = if backend == BackendKind::Sqlite {
                let optional = is_option_type(field_type);
                let value = match (field_meta.time_offset_datetime, optional) {
                    (true, true) => quote! {
                        entity.#field_name.as_ref().and_then(
                            ::graphql_orm::graphql::orm::in_memory_filters::sqlite_offset_datetime_text
                        )
                    },
                    (true, false) => quote! {
                        ::graphql_orm::graphql::orm::in_memory_filters::sqlite_offset_datetime_text(&entity.#field_name)
                    },
                    (false, true) => quote! {
                        entity.#field_name.as_ref().map(|value| value.to_string())
                    },
                    (false, false) => {
                        quote! { ::core::option::Option::Some(entity.#field_name.to_string()) }
                    }
                };
                quote! {
                    if let ::core::option::Option::Some(ref f) = self.#filter_field_name {
                        let __gom_date_value = #value;
                        match ::graphql_orm::graphql::orm::in_memory_filters::date_filter_truth_at(
                            __gom_date_value.as_deref(),
                            f,
                            calendar_today,
                        ) {
                            ::core::option::Option::Some(true) => {}
                            ::core::option::Option::Some(false) => return ::core::result::Result::Ok(::core::option::Option::Some(false)),
                            ::core::option::Option::None => _gom_unknown = true,
                        }
                    }
                }
            } else {
                quote! {}
            };
            Ok((input, sql, entity_match, is_empty_check, no_spatial_check))
        }
        _ => Err(syn::Error::new(
            field_name.span(),
            format!("Unsupported filter type: {}", filter_type),
        )),
    }
}
