use super::codegen_emit::emit_entity_tokens;
use super::codegen_fields::{
    collect_derived_scalars, collect_entity_fields, collect_order_expressions,
};
use super::entity_attrs::{
    bounded_generated_identifier, has_repository_entity_attribute, parse_entity_metadata,
    validate_backend_search_declarations,
};
use super::field_attrs::{
    collect_parsed_fields, generated_hidden_input_members, parse_field_metadata,
    validate_host_timestamp_fields,
};
use super::helpers::{
    humanize_identifier, semantic_classification_tokens, semantic_doc_description,
    validate_semantic_description,
};
use super::metadata::{EntityMetadata, OrdinaryIndexDirection};
use super::policy_rls::{rls_impl_tokens, validate_rls_columns};
use super::projections::build_derived_column_infos;
use super::sql_types::{
    chrono_temporal_type, is_mssql_string_type, is_option_type, is_plain_string_type,
    is_string_type, is_temporal_annotation, mssql_indexed_fields, option_inner_type,
    type_path_last_ident,
};
use super::visibility::{
    RelationCertifiedColumns, has_graphql_complex, has_policy_object_marker,
    relation_certified_columns, relation_column_identity, validate_owned_graphql_options,
};
use crate::backend::{
    BackendKind, backend_helper_import_tokens, backend_marker_tokens,
    backend_quote_identifier_path, backend_render_identifier_path, backend_row_type_tokens,
    resolve_backend,
};
use crate::naming::selected_field_case_rule;
use proc_macro2::TokenStream;
use quote::quote;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields};

pub(super) struct EntityCodegenContext<'a> {
    pub(super) input: &'a DeriveInput,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) fields: &'a syn::punctuated::Punctuated<syn::Field, syn::token::Comma>,
    pub(super) entity_meta: EntityMetadata,
    pub(super) identity_only: bool,
    pub(super) schema_only_override: bool,
    pub(super) schema_only: bool,
    pub(super) backend: BackendKind,
    pub(super) backend_marker: TokenStream,
    pub(super) row_type: TokenStream,
    pub(super) helper_import: TokenStream,
    pub(super) placeholder_body: TokenStream,
    pub(super) ci_like_body: TokenStream,
    pub(super) bool_sql_value_body: TokenStream,
    pub(super) spatial_sql_value_body: TokenStream,
    pub(super) current_updated_at_runtime: &'static str,
    pub(super) entity_name_lit: String,
    pub(super) backup_enabled: bool,
    pub(super) append_only: bool,
    pub(super) retention_policy: TokenStream,
    pub(super) backup_export_order: TokenStream,
    pub(super) backup_restore_order: TokenStream,
    pub(super) entity_description: String,
    pub(super) entity_classification: String,
    pub(super) entity_classification_tokens: TokenStream,
    pub(super) field_case_rule: &'static str,
    pub(super) read_policy: TokenStream,
    pub(super) write_policy: TokenStream,
    pub(super) policy_decision_declared: bool,
    pub(super) legacy_graphql_complex: bool,
    pub(super) externally_owned_object: bool,
    pub(super) owns_graphql_output: bool,
    pub(super) hosts_object_fields: bool,
    pub(super) plain_object: bool,
    pub(super) raw_table_name: String,
    pub(super) table_name: String,
    pub(super) sql_table: String,
    pub(super) rls_impl: TokenStream,
    pub(super) plural_name: String,
    pub(super) composite_unique_indexes: Vec<TokenStream>,
    pub(super) guarded_update_schema_method: TokenStream,
    pub(super) policy_object_witness: TokenStream,
    pub(super) hidden_input_member_defs: Vec<TokenStream>,
    pub(super) resolved_derived_scalars: Vec<crate::derived_scalar::ResolvedDerivedScalar>,
    pub(super) has_clock_derived_scalars: bool,
    pub(super) relation_certified_columns: RelationCertifiedColumns,
    pub(super) relation_readability_impl: TokenStream,
    pub(super) private_delete: bool,
    pub(super) private_delete_check: TokenStream,
    pub(super) aggregate_field_name: syn::Ident,
    pub(super) mssql_key_fields: std::collections::BTreeSet<String>,
    pub(super) resolved_type_checks: Vec<TokenStream>,
}

#[derive(Default)]
pub(super) struct EntityCodegenAccum {
    pub(super) object_field_names: Vec<String>,
    pub(super) declared_field_names: Vec<String>,
    pub(super) index_defs: Vec<TokenStream>,
    pub(super) column_names: Vec<String>,
    pub(super) search_column_names: Vec<String>,
    pub(super) search_base_columns: Vec<String>,
    pub(super) projected_column_names: std::collections::HashSet<String>,
    pub(super) mssql_parameter_types: Vec<TokenStream>,
    pub(super) column_defs: Vec<TokenStream>,
    pub(super) constraint_defs: Vec<TokenStream>,
    pub(super) primary_key_cols: Vec<String>,
    pub(super) primary_key_declarations: Vec<String>,
    pub(super) persisted_columns: Vec<String>,
    pub(super) where_input_fields: Vec<TokenStream>,
    pub(super) order_by_fields: Vec<TokenStream>,
    pub(super) public_order_by_field_count: usize,
    pub(super) repo_only_filter_identity_checks: Vec<TokenStream>,
    pub(super) filter_to_sql: Vec<TokenStream>,
    pub(super) filter_to_entity_match: Vec<TokenStream>,
    pub(super) filter_is_empty_checks: Vec<TokenStream>,
    pub(super) related_prepare: Vec<TokenStream>,
    pub(super) related_render: Vec<TokenStream>,
    pub(super) related_validate: Vec<TokenStream>,
    pub(super) related_present: Vec<TokenStream>,
    pub(super) related_clock_checks: Vec<TokenStream>,
    pub(super) related_derived_checks: Vec<TokenStream>,
    pub(super) related_clock_find: Vec<TokenStream>,
    pub(super) closure_stability_checks: Vec<TokenStream>,
    pub(super) filter_contains_spatial_checks: Vec<TokenStream>,
    pub(super) filter_validation_checks: Vec<TokenStream>,
    pub(super) filter_referenced_field_checks: Vec<TokenStream>,
    pub(super) from_row_fields: Vec<TokenStream>,
    pub(super) relation_metadata_defs: Vec<TokenStream>,
    pub(super) search_field_defs: Vec<TokenStream>,
    pub(super) search_json_path_defs: Vec<TokenStream>,
    pub(super) search_relation_defs: Vec<TokenStream>,
    pub(super) search_document_chunks: Vec<TokenStream>,
    pub(super) sortable_columns: Vec<(syn::Ident, String)>,
    pub(super) order_expression_parameter_arms: Vec<TokenStream>,
    pub(super) order_referenced_field_checks: Vec<TokenStream>,
    pub(super) search_relation_policy_tokens: Vec<TokenStream>,
    pub(super) order_expression_context_checks: Vec<TokenStream>,
    pub(super) relation_order_match_arms: Vec<TokenStream>,
    pub(super) relation_order_value_arms: Vec<TokenStream>,
    pub(super) relation_order_validate: Vec<TokenStream>,
    pub(super) relation_order_present: Vec<TokenStream>,
    pub(super) relation_order_prepare: Vec<TokenStream>,
    pub(super) order_by_graphql_names: std::collections::BTreeSet<String>,
    pub(super) order_by_rust_names: std::collections::BTreeSet<String>,
    pub(super) object_field_methods: Vec<TokenStream>,
    pub(super) scalar_object_fields: Vec<crate::scalar_object::Field>,
    pub(super) identity_field_methods: Vec<TokenStream>,
    pub(super) identity_field_names: Vec<&'static str>,
    pub(super) managed_version_api_name: Option<String>,
    pub(super) repository_field_policy_defs: Vec<TokenStream>,
    pub(super) sensitive_json_keys: std::collections::BTreeSet<String>,
    pub(super) persisted_field_rust_names: Vec<String>,
    pub(super) search_document_field_names: Vec<String>,
    pub(super) search_relation_field_checks: Vec<TokenStream>,
    pub(super) search_relation_traversal_checks: Vec<TokenStream>,
    pub(super) search_relation_hit_checks: Vec<TokenStream>,
    pub(super) subscription_field_policy_arms: Vec<TokenStream>,
    pub(super) semantic_field_defs: Vec<TokenStream>,
    pub(super) semantic_record_version: TokenStream,
    pub(super) semantic_lifetime: Option<TokenStream>,
    pub(super) aggregate_field_variants: Vec<TokenStream>,
    pub(super) aggregate_field_match_arms: Vec<TokenStream>,
    /// `TypedAggregateField::__check_text` arms of the `enum_text` fields.
    pub(super) aggregate_text_check_arms: Vec<TokenStream>,
    pub(super) derived_scalar_definitions: Vec<TokenStream>,
    pub(super) derived_scalar_entity_methods: Vec<TokenStream>,
    pub(super) derived_filter_present_checks: Vec<TokenStream>,
    pub(super) derived_clock_filter_present_checks: Vec<TokenStream>,
    pub(super) derived_order_field_variants: Vec<syn::Ident>,
    pub(super) derived_order_field_arms: Vec<TokenStream>,
    pub(super) derived_order_present_checks: Vec<TokenStream>,
    pub(super) derived_order_clock_checks: Vec<TokenStream>,
    pub(super) derived_order_sort_arms: Vec<TokenStream>,
    pub(super) relation_target_checks: Vec<TokenStream>,
    pub(super) sort_key_columns: Vec<TokenStream>,
    pub(super) sort_key_binds: Vec<TokenStream>,
    pub(super) sort_key_const_asserts: Vec<TokenStream>,
    pub(super) sort_key_pk_binds: Vec<TokenStream>,
}

impl EntityCodegenAccum {
    pub(super) fn new(index_defs: Vec<TokenStream>) -> Self {
        Self {
            index_defs,
            semantic_record_version: quote! { ::core::option::Option::None },
            ..Self::default()
        }
    }
}

// ============================================================================
// GraphQL Entity Code Generation
// ============================================================================

pub(crate) fn generate_graphql_entity(
    input: &DeriveInput,
) -> syn::Result<proc_macro2::TokenStream> {
    generate_entity_impl(input, false, false)
}

/// Reuse the generated identity resolvers inside a composed complex object.
///
/// Returns the resolvers and the GraphQL names of the fields they serve.
pub(crate) fn generate_complex_identity_fields(
    input: &DeriveInput,
) -> syn::Result<(proc_macro2::TokenStream, Vec<&'static str>)> {
    let mut names = Vec::new();
    let fields = generate_entity_tokens(input, false, Some(&mut names))?;
    Ok((fields, names))
}

/// Require the operations derive whenever a Federation key is declared.
///
/// `GraphQLEntity` cannot see the rest of the derive list, so it emits a
/// compile-time bound against a trait that only `GraphQLOperations` implements.
/// This turns "declared a key, generated nothing" into a diagnosed error.
pub(crate) fn federation_key_witness_tokens(
    attrs: &[syn::Attribute],
    struct_name: &syn::Ident,
) -> syn::Result<proc_macro2::TokenStream> {
    let metadata = parse_entity_metadata(attrs)?;
    if metadata.federation_keys.is_empty() && metadata.node_id.is_none() {
        return Ok(quote! {});
    }
    let witness = syn::Ident::new(
        &format!(
            "__GOM_FEDERATION_KEY_WITNESS_{}",
            struct_name.to_string().to_uppercase()
        ),
        struct_name.span(),
    );
    Ok(quote! {
        #[doc(hidden)]
        #[allow(dead_code)]
        const #witness: () = {
            const fn assert_generated_federation_keys<
                T: ::graphql_orm::graphql::federation::GeneratedFederationEntityKeys,
            >() {}
            assert_generated_federation_keys::<#struct_name>();
        };
    })
}

pub(crate) fn generate_graphql_schema_entity(
    input: &DeriveInput,
) -> syn::Result<proc_macro2::TokenStream> {
    generate_entity_impl(input, true, false)
}

pub(super) fn generate_entity_impl(
    input: &DeriveInput,
    schema_only_override: bool,
    identity_only: bool,
) -> syn::Result<proc_macro2::TokenStream> {
    let mut names = Vec::new();
    generate_entity_tokens(
        input,
        schema_only_override,
        identity_only.then_some(&mut names),
    )
}

/// With `identity_names`, return only the identity resolvers and record their names.
fn generate_entity_tokens(
    input: &DeriveInput,
    schema_only_override: bool,
    identity_names: Option<&mut Vec<&'static str>>,
) -> syn::Result<proc_macro2::TokenStream> {
    let identity_only = identity_names.is_some();
    let struct_name = &input.ident;
    let entity_meta = parse_entity_metadata(&input.attrs)?;
    // #851: a guarded entity says so through `DatabaseSchema`, and every
    // typed metadata constructor then records its table, so conversions that
    // would serve it without the update checks (the runtime IR) refuse it.
    // Other entities emit nothing.
    let mut guarded_update_schema_method = if entity_meta.update_expected_version_required.is_some()
        || entity_meta.update_assurance.is_some()
    {
        quote::quote! {
            fn __gom_guarded_update() -> bool {
                true
            }
        }
    } else {
        quote::quote! {}
    };
    if entity_meta.delete_expected_version_required.is_some() {
        guarded_update_schema_method.extend(quote::quote! {
            fn __gom_guarded_delete() -> bool {
                true
            }
        });
    }
    let backend = resolve_backend(
        entity_meta.backend.as_ref(),
        struct_name.span(),
        "graphql_entity",
    )?;
    if entity_meta.rls.is_some() && backend != BackendKind::Postgres {
        return Err(syn::Error::new_spanned(
            input,
            "#[graphql_rls] is only supported for the Postgres backend",
        ));
    }
    let backend_marker = backend_marker_tokens(backend);
    let row_type = backend_row_type_tokens(backend);
    let helper_import = backend_helper_import_tokens(backend);
    let placeholder_body = if backend == BackendKind::Postgres {
        quote! { ::std::format!("${}", index) }
    } else if backend == BackendKind::Mssql {
        quote! { ::std::format!("@P{}", index) }
    } else {
        quote! { "?".to_string() }
    };
    let ci_like_body = if backend == BackendKind::Postgres {
        quote! { ::std::format!("{} ILIKE {} ESCAPE '\\'", column, placeholder) }
    } else {
        quote! { ::std::format!("LOWER({}) LIKE LOWER({}) ESCAPE '\\'", column, placeholder) }
    };
    let bool_sql_value_body = if backend == BackendKind::Postgres || backend == BackendKind::Mssql {
        quote! { ::graphql_orm::graphql::orm::SqlValue::Bool(value) }
    } else {
        quote! { ::graphql_orm::graphql::orm::SqlValue::Int(if value { 1 } else { 0 }) }
    };
    let spatial_sql_value_body = if backend == BackendKind::Sqlite {
        quote! {
            ::graphql_orm::graphql::orm::spatial::canonical_geojson_sql_value(value, spatial)
                .map_err(E::from_sqlx_error)
        }
    } else {
        quote! {
            ::graphql_orm::graphql::orm::json_sql_value::<_, E>(value)
        }
    };

    let data = match &input.data {
        Data::Struct(data) => data,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "GraphQLEntity can only be derived for structs",
            ));
        }
    };

    let fields = match &data.fields {
        Fields::Named(fields) => &fields.named,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "GraphQLEntity requires named fields",
            ));
        }
    };

    if entity_meta.dependent_deletes {
        if backend == BackendKind::Mssql {
            return Err(syn::Error::new_spanned(
                input,
                "dependent_deletes supports SQLite and PostgreSQL only; MSSQL is unsupported",
            ));
        }
        let mut key_count = 0usize;
        for f in fields {
            if parse_field_metadata(f)?.is_primary_key {
                key_count += 1;
            }
        }
        if key_count != 1 {
            return Err(syn::Error::new_spanned(
                input,
                "dependent_deletes requires a single-column primary key; composite keys are unsupported",
            ));
        }
        for field in fields {
            let meta = parse_field_metadata(field)?;
            if meta
                .relation_from_fields
                .as_ref()
                .is_some_and(|f| f.len() > 1)
                || meta
                    .relation_to_fields
                    .as_ref()
                    .is_some_and(|f| f.len() > 1)
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "dependent_deletes does not support composite-key relations",
                ));
            }
        }
    }

    let parsed_fields = collect_parsed_fields(fields.iter())?;
    super::enum_text::validate_entity(&parsed_fields)?;
    super::field_attrs::validate_mssql_identity_fields(
        backend,
        &entity_meta,
        schema_only_override || entity_meta.schema_only,
        &parsed_fields,
    )?;
    let mut resolved_type_checks = Vec::new();
    // Generated updates target the physical updated_at column, including aliases.
    let current_updated_at_runtime = super::helpers::current_updated_at_expr(backend, fields)?;

    let entity_name_lit = struct_name.to_string();
    for parsed in &parsed_fields {
        let field = &parsed.field;
        let meta = &parsed.meta;
        if backend != BackendKind::Mssql {
            if meta.mssql_type.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "mssql_type requires backend = \"mssql\"",
                ));
            }
            if meta.mssql_money {
                return Err(syn::Error::new_spanned(
                    field,
                    "mssql_money requires backend = \"mssql\"",
                ));
            }
        } else if is_temporal_annotation(meta)
            && !meta.time_offset_datetime
            && meta.write
            && !meta.skip_db
            && !meta.is_relation
            && entity_meta.schema_policy.as_deref() != Some("external_read_only")
            && meta.mssql_type.is_none()
        {
            let ty = option_inner_type(&field.ty).unwrap_or(&field.ty);
            // A path name can nominate an inferred type. The generated
            // function signature requires it to resolve to that exact type.
            let expected = cfg!(feature = "chrono")
                .then(|| chrono_temporal_type(ty))
                .flatten()
                .map(|sql_type| match sql_type {
                    "DATE" => quote! { ::graphql_orm::__chrono::NaiveDate },
                    "DATETIMEOFFSET" => quote! {
                        ::graphql_orm::__chrono::DateTime<::graphql_orm::__chrono::FixedOffset>
                    },
                    _ if type_path_last_ident(ty).is_some_and(|name| name == "NaiveDateTime") => {
                        quote! { ::graphql_orm::__chrono::NaiveDateTime }
                    }
                    _ => quote! { ::graphql_orm::__chrono::DateTime<::graphql_orm::__chrono::Utc> },
                });
            if let Some(expected) = expected {
                resolved_type_checks.push(quote::quote_spanned! {ty.span()=>
                    const _: fn(#ty) -> #expected = |value| value;
                });
            } else {
                return Err(syn::Error::new_spanned(
                    field,
                    "SQL Server writable date-annotated field needs its physical column type. Add #[graphql_orm(mssql_type = \"DATETIME2\")] or the actual temporal type, or #[graphql_orm(mssql_type = \"NVARCHAR(MAX)\")] for text storage",
                ));
            }
        }
        if meta.enum_text {
            resolved_type_checks.push(super::enum_text::type_witness(&field.ty));
        } else if meta.mssql_type.as_deref().is_some_and(is_mssql_string_type) {
            let ty = option_inner_type(&field.ty).unwrap_or(&field.ty);
            // Rust resolves aliases after macro expansion. The function result
            // requires the declared text/temporal field to resolve to String.
            resolved_type_checks.push(quote::quote_spanned! {ty.span()=>
                const _: fn(#ty) -> ::std::string::String = |value| value;
            });
        }
    }
    let schema_only = schema_only_override || entity_meta.schema_only;
    validate_host_timestamp_fields(fields, !schema_only)?;
    if schema_only && !entity_meta.projections.is_empty() {
        return Err(syn::Error::new_spanned(
            input,
            "typed projections require GraphQLEntity; schema-only entities do not generate read APIs",
        ));
    }
    if let (true, Some(span)) = (schema_only, entity_meta.node_id) {
        return Err(syn::Error::new(
            span,
            "node_id requires GraphQLEntity and GraphQLOperations; a schema-only entity has no GraphQL object to resolve",
        ));
    }
    if schema_only && !entity_meta.federation_keys.is_empty() {
        return Err(syn::Error::new(
            entity_meta.federation_keys[0].span,
            "federation_key requires GraphQLEntity and GraphQLOperations; a schema-only entity has no GraphQL object to resolve",
        ));
    }
    if schema_only && entity_meta.retention_policy.is_some() {
        return Err(syn::Error::new_spanned(
            input,
            "retention_purge requires GraphQLEntity and GraphQLOperations generated repository types",
        ));
    }
    if entity_meta.retention_policy.is_some()
        && (backend == BackendKind::Mssql
            || matches!(
                entity_meta.schema_policy.as_deref(),
                Some("external_read_only")
            ))
    {
        return Err(syn::Error::new_spanned(
            struct_name,
            "retention_purge requires a managed writable sqlite or postgres entity",
        ));
    }
    if entity_meta.retention_policy.is_some() {
        for field in fields {
            let field_meta = parse_field_metadata(field)?;
            if field_meta.is_relation
                && field_meta.relation_target.as_deref() == Some(entity_name_lit.as_str())
                && field_meta.relation_on_delete.as_deref() == Some("cascade")
                && field_meta.relation_emit_foreign_key != Some(false)
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "retention_purge does not support a self-referential ON DELETE CASCADE because it could exceed the explicit row limit",
                ));
            }
        }
    }
    let backup_enabled = entity_meta.backup_enabled.unwrap_or(true);
    let append_only = entity_meta.append_only;
    let retention_policy = entity_meta
        .retention_policy
        .as_ref()
        .map(|policy| {
            let lit = syn::LitStr::new(policy, struct_name.span());
            quote! { ::core::option::Option::Some(#lit) }
        })
        .unwrap_or_else(|| quote! { ::core::option::Option::None });
    let backup_export_order = entity_meta
        .backup_export_order
        .map(|order| quote! { ::core::option::Option::Some(#order) })
        .unwrap_or_else(|| quote! { ::core::option::Option::None });
    let backup_restore_order = entity_meta
        .backup_restore_order
        .map(|order| quote! { ::core::option::Option::Some(#order) })
        .unwrap_or_else(|| quote! { ::core::option::Option::None });
    let graphql_rename_fields = entity_meta.graphql_rename_fields.as_deref();
    let serde_rename_all = entity_meta.serde_rename_all.as_deref();
    let entity_description = entity_meta
        .description
        .clone()
        .or(semantic_doc_description(&input.attrs)?)
        .unwrap_or_else(|| humanize_identifier(&struct_name.to_string()));
    validate_semantic_description(&entity_description, struct_name.span())?;
    let entity_classification = if entity_meta.classification.is_empty() {
        "internal"
    } else {
        entity_meta.classification.as_str()
    };
    let entity_classification_tokens =
        semantic_classification_tokens(entity_classification, struct_name.span())?;
    let field_case_rule = selected_field_case_rule();
    let read_policy = entity_meta
        .read_policy
        .as_ref()
        .map(|policy| {
            let lit = syn::LitStr::new(policy, struct_name.span());
            quote! { ::core::option::Option::Some(#lit) }
        })
        .unwrap_or_else(|| quote! { ::core::option::Option::None });
    let write_policy = entity_meta
        .write_policy
        .as_ref()
        .map(|policy| {
            let lit = syn::LitStr::new(policy, struct_name.span());
            quote! { ::core::option::Option::Some(#lit) }
        })
        .unwrap_or_else(|| quote! { ::core::option::Option::None });
    // An entity-level `auth = "none"` is an explicit decision to be public.
    let policy_decision_declared = entity_meta.policy_open
        || entity_meta.read_policy.is_some()
        || entity_meta.write_policy.is_some()
        || entity_meta.auth.as_deref() == Some("none");
    let legacy_graphql_complex = has_graphql_complex(&input.attrs)?;
    // Rustc removes derive lists before invoking derives. Valid externally owned
    // objects opt into complex or schema_only, so check those ownership modes.
    // Pure GraphQLSchemaEntity metadata does not own a GraphQL read contract.
    let externally_owned_object = legacy_graphql_complex || entity_meta.schema_only;
    if let Some(span) = entity_meta.object_fields
        && identity_names.is_none()
    {
        // Handwritten fields join the object this derive generates. An entity
        // whose object is owned elsewhere has no such object to join.
        let owner = if legacy_graphql_complex {
            Some(
                "`#[graphql(complex)]`: a `SimpleObject` entity composes handwritten fields with `#[graphql_orm(compose_complex_object)]` and `#[graphql_orm::graphql_complex_object]`",
            )
        } else if schema_only || has_repository_entity_attribute(&input.attrs) {
            Some("an entity that has no generated GraphQL object")
        } else {
            None
        };
        if let Some(owner) = owner {
            return Err(syn::Error::new(
                span,
                format!("`#[graphql_orm(object_fields)]` cannot be combined with {owner}"),
            ));
        }
    }
    let owns_graphql_output =
        !schema_only && !legacy_graphql_complex && !has_repository_entity_attribute(&input.attrs);
    if owns_graphql_output {
        validate_owned_graphql_options(&input.attrs, fields.iter())?;
    }
    let hosts_object_fields = entity_meta.object_fields.is_some();
    // A `graphql_policy_object` marker must come with the guard that attribute
    // installs; the attribute also implements this witness trait.
    let mut policy_object_witness = quote! {};
    if !schema_only_override && externally_owned_object {
        for field in fields {
            let meta = parse_field_metadata(field)?;
            if !meta.orm_readable() && !meta.graphql_object_skip {
                return Err(syn::Error::new_spanned(
                    field,
                    "unreadable SimpleObject field: private, read = false, and input_only require #[graphql(skip)]; add #[graphql(skip)] to this field or place #[graphql_orm::graphql_policy_object] before the derives with #[graphql(complex)]",
                ));
            }
            // SimpleObject getters apply no ORM column policy by themselves.
            if meta.read_policy.is_some() && !meta.is_relation && !meta.graphql_object_skip {
                if !has_policy_object_marker(&input.attrs) {
                    return Err(syn::Error::new_spanned(
                        field,
                        "SimpleObject field read_policy is not enforced by SimpleObject; place #[graphql_orm::graphql_policy_object] before the derives with #[graphql(complex)], or add #[graphql(skip)] to this field",
                    ));
                }
                policy_object_witness = quote! {
                    const _: fn() = ::graphql_orm::graphql::__policy_object::assert_installed::<#struct_name>;
                };
            }
        }
    }
    let raw_table_name = entity_meta.table_name.as_deref().unwrap_or("unknown");
    if crate::backend::backend_table_name_is_reserved(backend, raw_table_name) {
        return Err(syn::Error::new_spanned(
            struct_name,
            format!(
                "table `{raw_table_name}` is not allowed: `__gom_self`, `__gom_row_<n>`, `__gom_visibility_<n>` and `__gom_closure_<n>` (with any `_<suffix>`) are the row aliases and common table expressions that generated read-policy SQL renders"
            ),
        ));
    }
    let table_name = backend_quote_identifier_path(backend, raw_table_name);
    if let Some(rls) = entity_meta.rls.as_ref() {
        validate_rls_columns(rls, fields.iter())?;
    }
    let rls_impl = rls_impl_tokens(
        struct_name,
        &struct_name.to_string(),
        &table_name,
        entity_meta.rls.as_ref(),
        entity_meta.retention_policy.is_some(),
    );
    let plural_name = entity_meta
        .plural_name
        .as_ref()
        .map(syn::LitStr::value)
        .unwrap_or_else(|| format!("{}s", struct_name));
    let composite_unique_indexes = entity_meta
        .unique_composite
        .iter()
        .map(|cols| {
            let col_lits = cols
                .iter()
                .map(|c| syn::LitStr::new(c, struct_name.span()))
                .collect::<Vec<_>>();
            quote! { &[#(#col_lits),*] }
        })
        .collect::<Vec<_>>();
    let mut index_defs = Vec::new();
    for index in &entity_meta.indexes {
        let mut db_columns = Vec::new();
        for requested in &index.columns {
            let field = fields
                .iter()
                .find(|field| field.ident.as_ref().is_some_and(|ident| ident == requested))
                .ok_or_else(|| {
                    syn::Error::new_spanned(
                        struct_name,
                        format!("index references unknown field `{requested}`"),
                    )
                })?;
            let field_meta = parse_field_metadata(field)?;
            if field_meta.is_relation || field_meta.skip_db {
                return Err(syn::Error::new_spanned(
                    field,
                    "index columns must be persisted scalar fields",
                ));
            }
            db_columns.push(field_meta.db_column.unwrap_or_else(|| requested.clone()));
        }
        let name = index.name.clone().unwrap_or_else(|| {
            bounded_generated_identifier(format!("idx_{}_{}", raw_table_name, db_columns.join("_")))
        });
        let columns = db_columns
            .iter()
            .map(|column| syn::LitStr::new(column, struct_name.span()))
            .collect::<Vec<_>>();
        let directions = index
            .directions
            .iter()
            .map(|direction| match direction {
                OrdinaryIndexDirection::Asc => {
                    quote! { ::graphql_orm::graphql::orm::IndexDirection::Asc }
                }
                OrdinaryIndexDirection::Desc => {
                    quote! { ::graphql_orm::graphql::orm::IndexDirection::Desc }
                }
            })
            .collect::<Vec<_>>();
        let base = if index.unique {
            quote! {
                ::graphql_orm::graphql::orm::IndexDef::new(#name, &[#(#columns),*]).unique()
            }
        } else {
            quote! {
                ::graphql_orm::graphql::orm::IndexDef::new(#name, &[#(#columns),*])
            }
        };
        if directions.is_empty() {
            index_defs.push(base);
        } else {
            index_defs.push(quote! { #base.with_directions(&[#(#directions),*]) });
        }
    }

    for conditional in &entity_meta.conditional_indexes {
        if backend != BackendKind::Mssql && conditional.predicate_not_null {
            return Err(syn::Error::new_spanned(
                struct_name,
                "predicate_not_null is currently supported on SQL Server only",
            ));
        }
        if backend == BackendKind::Mssql && !conditional.predicate_not_null {
            return Err(syn::Error::new_spanned(
                struct_name,
                "SQL Server conditional indexes require predicate_not_null = true",
            ));
        }
        let mut db_columns = Vec::new();
        for requested in &conditional.columns {
            let field = fields
                .iter()
                .find(|field| field.ident.as_ref().is_some_and(|ident| ident == requested))
                .ok_or_else(|| {
                    syn::Error::new_spanned(
                        struct_name,
                        format!("conditional_index references unknown field `{requested}`"),
                    )
                })?;
            let meta = parse_field_metadata(field)?;
            if meta.is_relation || meta.skip_db {
                return Err(syn::Error::new_spanned(
                    field,
                    "conditional_index columns must be persisted scalar fields",
                ));
            }
            db_columns.push(meta.db_column.unwrap_or_else(|| requested.clone()));
        }
        let predicate_rust_field = conditional
            .predicate_field
            .as_deref()
            // The declared predicate field was resolved before emitting the index.
            .expect("validated conditional predicate field");
        let predicate_field = fields
            .iter()
            .find(|field| {
                field
                    .ident
                    .as_ref()
                    .is_some_and(|ident| ident == predicate_rust_field)
            })
            .ok_or_else(|| {
                syn::Error::new_spanned(
                    struct_name,
                    format!(
                        "conditional_index references unknown predicate field `{predicate_rust_field}`"
                    ),
                )
            })?;
        let predicate_meta = parse_field_metadata(predicate_field)?;
        let predicate_type = option_inner_type(&predicate_field.ty).unwrap_or(&predicate_field.ty);
        if predicate_meta.is_relation
            || predicate_meta.skip_db
            || (!conditional.predicate_not_null
                && !predicate_meta.enum_text
                && !is_string_type(predicate_type))
        {
            return Err(syn::Error::new_spanned(
                predicate_field,
                if conditional.predicate_not_null {
                    "conditional_index predicate_field must be persisted"
                } else {
                    "conditional_index predicate_field must be a persisted String or Option<String>"
                },
            ));
        }
        let predicate_column = predicate_meta
            .db_column
            .unwrap_or_else(|| predicate_rust_field.to_string());
        let mut values = conditional.predicate_values.clone();
        values.sort();
        values.dedup();
        if values.iter().any(String::is_empty) {
            return Err(syn::Error::new_spanned(
                predicate_field,
                "conditional_index predicate values cannot be empty",
            ));
        }
        let name = conditional.name.clone().unwrap_or_else(|| {
            format!(
                "{}_{}_{}_where_{}",
                if conditional.unique { "uidx" } else { "idx" },
                raw_table_name.replace('.', "_"),
                db_columns.join("_"),
                predicate_column
            )
        });
        let columns = db_columns
            .iter()
            .map(|column| syn::LitStr::new(column, struct_name.span()))
            .collect::<Vec<_>>();
        let values = values
            .iter()
            .map(|value| syn::LitStr::new(value, struct_name.span()))
            .collect::<Vec<_>>();
        let base = if conditional.unique {
            quote! { ::graphql_orm::graphql::orm::IndexDef::new(#name, &[#(#columns),*]).unique() }
        } else {
            quote! { ::graphql_orm::graphql::orm::IndexDef::new(#name, &[#(#columns),*]) }
        };
        index_defs.push(if conditional.predicate_not_null {
            quote! { #base.where_not_null(#predicate_column) }
        } else {
            quote! { #base.where_in(#predicate_column, &[#(#values),*]) }
        });
    }

    // Collect field info
    let sql_table = backend_render_identifier_path(backend, &table_name);
    // Only ordinary objects owned by this derive use the shared static dispatch
    // table (including spatial, managed RecordVersion, NodeId, federation_key,
    // and derived_scalar fields).
    let plain_object = owns_graphql_output && !hosts_object_fields;
    // GraphQL name of the managed record version field, also served as
    // `RecordVersion`; none for CAS-only versions and unversioned entities.
    let hidden_input_member_defs = generated_hidden_input_members(
        struct_name,
        fields,
        &entity_meta,
        entity_classification,
        graphql_rename_fields,
        serde_rename_all,
    )?;
    let has_sort_keys = validate_sort_normalizer_fields(backend, &entity_meta, &parsed_fields)?;
    if has_sort_keys {
        guarded_update_schema_method.extend(quote::quote! {
            fn __gom_has_sort_keys() -> bool {
                true
            }
        });
    }
    if parsed_fields.iter().any(|parsed| parsed.meta.enum_text) {
        guarded_update_schema_method.extend(quote::quote! {
            fn __gom_has_enum_text() -> bool {
                true
            }
        });
    }
    let derived_column_infos = build_derived_column_infos(
        &parsed_fields,
        backend,
        graphql_rename_fields,
        serde_rename_all,
    );
    let resolved_derived_scalars = crate::derived_scalar::resolve_derived_scalars(
        struct_name,
        &entity_meta.derived_scalars,
        &derived_column_infos,
        graphql_rename_fields,
        serde_rename_all,
    )?;
    let has_clock_derived_scalars = resolved_derived_scalars.iter().any(|d| d.uses_clock);
    if let Some(table) = entity_meta.table_name.as_deref() {
        crate::backend::validate_declared_identifier_path(
            backend,
            table,
            entity_meta.table_span.unwrap_or_else(|| struct_name.span()),
            "table",
        )?;
    }
    for parsed in &parsed_fields {
        if let Some(column) = parsed.meta.db_column.as_deref() {
            crate::backend::validate_declared_column(
                backend,
                column,
                parsed
                    .meta
                    .db_column_span
                    .unwrap_or_else(|| parsed.field.span()),
            )?;
        }
    }
    validate_backend_search_declarations(backend, &entity_meta, &parsed_fields)?;
    let relation_readability_columns = parsed_fields
        .iter()
        .filter(|parsed| !parsed.meta.is_relation && !parsed.meta.skip_db)
        .flat_map(|parsed| {
            let rust_name = parsed
                .field
                .ident
                .as_ref()
                .expect("named struct field")
                .to_string();
            let db_col = parsed.meta.db_column.as_deref().unwrap_or(&rust_name);
            let column = relation_column_identity(backend, db_col, false);
            let readable = parsed.meta.graphql_readable();
            let mut entries = vec![quote! { (#column, #readable) }];
            if let Some(shadow_col) = parsed.meta.resolved_sort_column(db_col) {
                let shadow_identity = relation_column_identity(backend, &shadow_col, false);
                entries.push(quote! { (#shadow_identity, false) });
            }
            entries
        });
    let relation_certified_columns = relation_certified_columns(
        backend,
        raw_table_name,
        &parsed_fields,
        schema_only_override || externally_owned_object,
    );
    // An API coordinate must identify one policy, even if the colliding
    // storage slot is skipped and would never appear in the object SDL.
    let mut policy_names = std::collections::HashSet::new();
    let unique_policy_names = parsed_fields.iter().all(|parsed| {
        let name = parsed.field.ident.as_ref().unwrap().to_string();
        policy_names.insert(crate::naming::graphql_field_name(
            &parsed.meta,
            &name,
            entity_meta.graphql_rename_fields.as_deref(),
            entity_meta.serde_rename_all.as_deref(),
        ))
    });
    let private_delete = parsed_fields
        .iter()
        .any(|f| !f.meta.relation_hidden_source_keys.is_empty());
    if !unique_policy_names && private_delete {
        return Err(syn::Error::new_spanned(
            struct_name,
            "hidden_source_key requires unambiguous field policy names",
        ));
    }
    // Include the implicit id and every component, even outside the join.
    // Check the same normalized names and shadow aliases as the tuple proof.
    let explicit_pk = parsed_fields
        .iter()
        .any(|f| !f.meta.is_relation && !f.meta.skip_db && f.meta.is_primary_key);
    let private_delete_check = if private_delete {
        super::row_decode::private_delete_check(backend, &parsed_fields, explicit_pk)
    } else {
        quote! {}
    };
    let case_sensitive = backend == BackendKind::Postgres;
    let mut identity_checks = Vec::new();
    let propagation_columns = parsed_fields
        .iter()
        .filter(|f| !f.meta.is_relation && !f.meta.skip_db)
        .flat_map(|f| {
            let rust = f.field.ident.as_ref().unwrap().to_string();
            let db = f.meta.db_column.as_deref().unwrap_or(&rust);
            let name = relation_column_identity(backend, db, true);
            let allowed = unique_policy_names
                && !schema_only
                && !has_repository_entity_attribute(&input.attrs)
                && f.meta.subscribe
                && !f.meta.graphql_skip
                && !f.meta.subscription_custom_resolver
                && super::visibility::graphql_output_is_statically_readable(
                    &f.field,
                    &f.meta,
                    owns_graphql_output,
                    &input.attrs,
                    true,
                );
            let kind = super::visibility::exact_key_kind(f);
            if f.meta.is_primary_key || (!explicit_pk && rust == "id") {
                identity_checks.push(quote! {
                    ::graphql_orm::graphql::orm::generated_propagation_column(
                        <Self as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::PROPAGATION_COLUMNS,
                        #name, #case_sensitive, ::std::option::Option::Some(#kind))
                });
            }
            let mut entries = vec![quote! { (#name, #allowed, #kind) }];
            if let Some(shadow) = f.meta.resolved_sort_column(db) {
                let name = relation_column_identity(backend, &shadow, true);
                entries.push(quote! { (#name, false, 0) });
            }
            entries
        }).collect::<Vec<_>>();
    let has_identity =
        !identity_checks.is_empty() && !relation_certified_columns.internal_join.is_empty();
    let relation_server_only_columns = &relation_certified_columns.server_only;
    let relation_internal_unreadable_columns = &relation_certified_columns.internal_unreadable;
    let relation_internal_join_columns = &relation_certified_columns.internal_join;
    let relation_readability_impl = quote! {
        impl ::graphql_orm::graphql::orm::GeneratedRelationReadability for #struct_name {
            const PROPAGATION_IDENTITY: bool = #has_identity #(&& #identity_checks)*;
            const PROPAGATION_COLUMNS: &'static [(&'static str, bool, u8)] = &[#(#propagation_columns),*];
            const COLUMNS: &'static [(&'static str, bool)] = &[#(#relation_readability_columns),*];
            const SERVER_ONLY_COLUMNS: &'static [&'static str] = &[#(#relation_server_only_columns),*];
            const INTERNAL_UNREADABLE_COLUMNS: &'static [&'static str] = &[#(#relation_internal_unreadable_columns),*];
            const INTERNAL_JOIN_COLUMNS: &'static [&'static str] = &[#(#relation_internal_join_columns),*];
        }
    };
    let aggregate_field_name = quote::format_ident!("{}AggregateField", struct_name);

    let mssql_key_fields = mssql_indexed_fields(&parsed_fields, &entity_meta);

    let entity_classification = entity_classification.to_owned();
    let raw_table_name = raw_table_name.to_owned();
    let ctx = EntityCodegenContext {
        input,
        struct_name,
        fields,
        entity_meta,
        identity_only,
        schema_only_override,
        schema_only,
        backend,
        backend_marker,
        row_type,
        helper_import,
        placeholder_body,
        ci_like_body,
        bool_sql_value_body,
        spatial_sql_value_body,
        current_updated_at_runtime,
        entity_name_lit,
        backup_enabled,
        append_only,
        retention_policy,
        backup_export_order,
        backup_restore_order,
        entity_description,
        entity_classification,
        entity_classification_tokens,
        field_case_rule,
        read_policy,
        write_policy,
        policy_decision_declared,
        legacy_graphql_complex,
        externally_owned_object,
        owns_graphql_output,
        hosts_object_fields,
        plain_object,
        raw_table_name,
        table_name,
        sql_table,
        rls_impl,
        plural_name,
        composite_unique_indexes,
        guarded_update_schema_method,
        policy_object_witness,
        hidden_input_member_defs,
        resolved_derived_scalars,
        has_clock_derived_scalars,
        relation_certified_columns,
        relation_readability_impl,
        private_delete,
        private_delete_check,
        aggregate_field_name,
        mssql_key_fields,
        resolved_type_checks,
    };
    let mut accum = EntityCodegenAccum::new(index_defs);

    collect_entity_fields(&ctx, &parsed_fields, &mut accum)?;
    collect_derived_scalars(&ctx, &derived_column_infos, &mut accum)?;
    collect_order_expressions(&ctx, &mut accum)?;
    emit_entity_tokens(&ctx, &parsed_fields, accum, identity_names)
}

fn validate_sort_normalizer_fields(
    backend: BackendKind,
    entity_meta: &EntityMetadata,
    parsed_fields: &[super::metadata::ParsedField],
) -> syn::Result<bool> {
    let has_explicit_pk = parsed_fields.iter().any(|parsed| {
        !parsed.meta.is_relation && !parsed.meta.skip_db && parsed.meta.is_primary_key
    });
    let is_external = matches!(
        entity_meta.schema_policy.as_deref(),
        Some("external_read_only" | "external_writable")
    );

    let normalize_col_key = |col: &str| {
        let identity = relation_column_identity(backend, col, false);
        if backend == BackendKind::Postgres {
            identity
        } else {
            identity.to_ascii_lowercase()
        }
    };

    let mut persisted_cols: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut set_null_fk_fields: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for parsed in parsed_fields {
        let rust_name = parsed
            .field
            .ident
            .as_ref()
            .expect("named field")
            .to_string();
        if parsed.meta.is_relation {
            if parsed.meta.relation_on_delete.as_deref() == Some("set_null") {
                let source_fields = parsed.meta.relation_from_fields.clone().unwrap_or_else(|| {
                    vec![parsed.meta.relation_from.clone().unwrap_or_else(|| {
                        super::helpers::default_relation_source_field(parsed_fields)
                    })]
                });
                for source_field in source_fields {
                    set_null_fk_fields
                        .entry(source_field)
                        .or_insert_with(|| rust_name.clone());
                }
            }
            continue;
        }
        if parsed.meta.skip_db {
            continue;
        }
        let db_col = parsed.meta.db_column.as_deref().unwrap_or(&rust_name);
        persisted_cols
            .entry(normalize_col_key(db_col))
            .or_default()
            .push(rust_name);
    }

    let mut seen_shadow_cols = std::collections::HashSet::new();
    let mut has_sort_keys = false;

    for parsed in parsed_fields {
        let meta = &parsed.meta;
        if meta.sort_normalizer.is_none() {
            continue;
        }
        has_sort_keys = true;
        let field = &parsed.field;
        let span = meta.sort_normalizer_span.unwrap_or_else(|| field.span());
        let rust_name = field.ident.as_ref().expect("named field").to_string();
        let is_pk = meta.is_primary_key || (!has_explicit_pk && rust_name == "id");

        if meta.is_relation {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a relation field",
            ));
        }
        if meta.skip_db {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a skip_db field",
            ));
        }
        if is_pk {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a primary key field",
            ));
        }
        if meta.is_private {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a private field",
            ));
        }
        if meta.spatial.is_some() {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a spatial field",
            ));
        }
        if meta.is_json_field {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a json field",
            ));
        }
        if !meta.sortable {
            return Err(syn::Error::new(
                span,
                "sort_normalizer requires #[sortable] on this field (add #[sortable] to enable canonical ordering)",
            ));
        }
        if !meta.order {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be combined with order = false",
            ));
        }
        let unwrapped = option_inner_type(&field.ty).unwrap_or(&field.ty);
        if is_option_type(unwrapped) || !is_plain_string_type(&field.ty) {
            return Err(syn::Error::new(
                span,
                "sort_normalizer currently supports only String and Option<String> fields",
            ));
        }
        if meta.is_boolean_field {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a boolean field",
            ));
        }
        if meta.decimal.is_some() {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a decimal field",
            ));
        }
        if meta.mssql_money {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on an mssql_money field",
            ));
        }
        if meta.is_version || meta.managed_version {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a version field",
            ));
        }
        let ts = meta.timestamp_behavior(&rust_name);
        if meta.is_date_field
            || meta.time_offset_datetime
            || meta.host_managed_timestamp
            || ts.exclude_input
            || ts.update_updated_at
        {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a timestamp or date field",
            ));
        }
        if meta
            .auto_generated
            .is_some_and(super::metadata::AutoGeneratedMode::is_generated)
        {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on an auto_generated field",
            ));
        }
        if meta.default.is_some() {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be used on a field with a database default",
            ));
        }
        if meta.transform_read.is_some() {
            return Err(syn::Error::new(
                span,
                "sort_normalizer cannot be combined with transform(read = ...)",
            ));
        }
        if let Some(relation_name) = set_null_fk_fields.get(&rust_name) {
            return Err(syn::Error::new(
                span,
                format!(
                    "sort_normalizer cannot be used on field `{rust_name}` referenced by relation `{relation_name}` with on_delete = \"set_null\": database-level ON DELETE SET NULL clears the source column without clearing the sort-key shadow column"
                ),
            ));
        }
        if is_external && meta.sort_column.is_none() {
            return Err(syn::Error::new(
                span,
                "sort_normalizer on an external_read_only or external_writable entity requires an explicit sort_column = \"...\" naming the externally provisioned binary column",
            ));
        }

        let db_col = meta.db_column.as_deref().unwrap_or(&rust_name);
        let source_col_key = normalize_col_key(db_col);
        if let Some(other_field) = persisted_cols
            .get(&source_col_key)
            .and_then(|names| names.iter().find(|other| other.as_str() != rust_name))
        {
            return Err(syn::Error::new(
                span,
                format!(
                    "sort_normalizer cannot be used on field `{rust_name}` because it shares physical column `{db_col}` with field `{other_field}`: writes through the aliased field would bypass the sort-key shadow column"
                ),
            ));
        }
        let shadow_col = meta
            .resolved_sort_column(db_col)
            .expect("sort_normalizer is present");
        let col_span = meta.sort_column_span.unwrap_or(span);
        if shadow_col.trim().is_empty() {
            return Err(syn::Error::new(col_span, "sort_column must not be empty"));
        }
        if shadow_col.contains('.') {
            return Err(syn::Error::new(
                col_span,
                "sort_column must be a bare column name, not a qualified path",
            ));
        }
        if shadow_col.len() > 63 {
            return Err(syn::Error::new(
                col_span,
                format!(
                    "sort key shadow column `{shadow_col}` exceeds 63 bytes; specify a shorter name with #[graphql_orm(sort_column = \"...\")]"
                ),
            ));
        }
        if shadow_col.to_ascii_lowercase().starts_with("__gom_") {
            return Err(syn::Error::new(
                col_span,
                format!(
                    "sort key shadow column `{shadow_col}` cannot start with `__gom_`; specify a different name with #[graphql_orm(sort_column = \"...\")]"
                ),
            ));
        }
        crate::backend::validate_declared_identifier_path(
            backend,
            &shadow_col,
            col_span,
            "sort_column",
        )?;
        let shadow_key = normalize_col_key(&shadow_col);
        if persisted_cols.contains_key(&shadow_key) || !seen_shadow_cols.insert(shadow_key) {
            return Err(syn::Error::new(
                col_span,
                format!(
                    "sort key shadow column `{shadow_col}` collides with an existing column; specify a distinct name with #[graphql_orm(sort_column = \"...\")]"
                ),
            ));
        }
    }

    Ok(has_sort_keys)
}
