use super::*;
use crate::backend::{backend_marker_tokens, backend_render_identifier_path, resolve_backend};
use crate::entity::{
    RelationConditionMetadata, RelationConditionValue, RelationKeyDisclosure,
    collect_parsed_fields, graphql_relation_target_checks, has_graphql_complex,
    parse_entity_metadata, relation_certified_columns, relation_change_propagation_tokens,
    relation_delete_policy_tokens, relation_generated_output_is_statically_readable,
    relation_key_disclosure_mask, relation_key_visibility_tokens, relation_target_ident,
    resolver_auth_mode_tokens, validate_graphql_relation_keys,
};
use crate::naming::graphql_field_name;
use crate::relationship_contract::GeneratedRelationshipArgumentContract;
use syn::spanned::Spanned;

struct RelationDef {
    field_name: syn::Ident,
    rust_name: String,
    graphql_name: String,
    read_policy: Option<String>,
    statically_readable: bool,
    description: String,
    target_type_str: String,
    target_span: proc_macro2::Span,
    source_columns: Vec<String>,
    fk_columns: Vec<String>,
    is_multiple: bool,
    source_field_idents: Vec<syn::Ident>,
    source_kinds: Vec<RelationValueKind>,
    source_optional: Vec<bool>,
    emit_foreign_key: bool,
    on_delete: proc_macro2::TokenStream,
    propagate_change: proc_macro2::TokenStream,
    source_condition: Option<ResolvedSourceCondition>,
    target_condition: Option<RelationConditionMetadata>,
    /// A server-only or internal key: batched rows associate by database match identity.
    associate_by_match: bool,
    /// Per-pair static key visibility matching `source_columns` / `fk_columns`.
    key_disclosures: Vec<RelationKeyDisclosure>,
}

struct ResolvedSourceCondition {
    field_name: syn::Ident,
    kind: RelationValueKind,
    optional: bool,
    value: RelationConditionValue,
}

#[derive(Copy, Clone)]
pub(crate) enum RelationValueKind {
    String,
    Uuid,
    Int,
    Float,
    Bool,
}

pub(crate) fn classify_relation_value_type(ty: &syn::Type) -> Option<(RelationValueKind, bool)> {
    let mut current = ty;
    let mut is_option = false;

    loop {
        match current {
            syn::Type::Path(type_path) => {
                let segment = type_path.path.segments.last()?;
                let name = segment.ident.to_string();
                if name == "Option" {
                    if let syn::PathArguments::AngleBracketed(args) = &segment.arguments
                        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
                    {
                        current = inner;
                        is_option = true;
                        continue;
                    }
                    return None;
                }

                let kind = match name.as_str() {
                    "String" => RelationValueKind::String,
                    "Uuid" => RelationValueKind::Uuid,
                    "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64"
                    | "usize" => RelationValueKind::Int,
                    "f32" | "f64" => RelationValueKind::Float,
                    "bool" => RelationValueKind::Bool,
                    _ => return None,
                };
                return Some((kind, is_option));
            }
            _ => return None,
        }
    }
}

pub(crate) fn relation_key_part_kind_tokens(kind: RelationValueKind) -> proc_macro2::TokenStream {
    match kind {
        RelationValueKind::String => {
            quote! { ::graphql_orm::graphql::loaders::RelationKeyPartKind::String }
        }
        RelationValueKind::Uuid => {
            quote! { ::graphql_orm::graphql::loaders::RelationKeyPartKind::Uuid }
        }
        RelationValueKind::Int => {
            quote! { ::graphql_orm::graphql::loaders::RelationKeyPartKind::Int }
        }
        RelationValueKind::Float => {
            quote! { ::graphql_orm::graphql::loaders::RelationKeyPartKind::Float }
        }
        RelationValueKind::Bool => {
            quote! { ::graphql_orm::graphql::loaders::RelationKeyPartKind::Bool }
        }
    }
}

fn condition_value_matches_kind(value: &RelationConditionValue, kind: RelationValueKind) -> bool {
    matches!(
        (value, kind),
        (RelationConditionValue::String(_), RelationValueKind::String)
            | (RelationConditionValue::Integer(_), RelationValueKind::Int)
            | (RelationConditionValue::Float(_), RelationValueKind::Float)
            | (RelationConditionValue::Boolean(_), RelationValueKind::Bool)
    )
}

fn condition_sql_value_tokens(value: &RelationConditionValue) -> proc_macro2::TokenStream {
    match value {
        RelationConditionValue::String(value) => {
            quote! { ::graphql_orm::graphql::orm::SqlValue::String(#value.to_owned()) }
        }
        RelationConditionValue::Integer(value) => {
            quote! { ::graphql_orm::graphql::orm::SqlValue::Int(#value) }
        }
        RelationConditionValue::Float(value) => {
            quote! { ::graphql_orm::graphql::orm::SqlValue::Float(#value) }
        }
        RelationConditionValue::Boolean(value) => {
            quote! { ::graphql_orm::graphql::orm::SqlValue::Bool(#value) }
        }
    }
}

fn source_condition_tokens(
    condition: Option<&ResolvedSourceCondition>,
    receiver: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    let Some(condition) = condition else {
        return quote! { true };
    };
    let field_name = &condition.field_name;
    match (&condition.value, condition.kind, condition.optional) {
        (RelationConditionValue::String(value), RelationValueKind::String, false) => {
            quote! { #receiver.#field_name == #value }
        }
        (RelationConditionValue::String(value), RelationValueKind::String, true) => {
            quote! { #receiver.#field_name.as_deref() == ::core::option::Option::Some(#value) }
        }
        (RelationConditionValue::Integer(value), RelationValueKind::Int, false) => {
            quote! { (#receiver.#field_name as i64) == #value }
        }
        (RelationConditionValue::Integer(value), RelationValueKind::Int, true) => {
            quote! { #receiver.#field_name.is_some_and(|value| (value as i64) == #value) }
        }
        (RelationConditionValue::Float(value), RelationValueKind::Float, false) => {
            quote! { (#receiver.#field_name as f64) == #value }
        }
        (RelationConditionValue::Float(value), RelationValueKind::Float, true) => {
            quote! { #receiver.#field_name.is_some_and(|value| (value as f64) == #value) }
        }
        (RelationConditionValue::Boolean(value), RelationValueKind::Bool, false) => {
            quote! { #receiver.#field_name == #value }
        }
        (RelationConditionValue::Boolean(value), RelationValueKind::Bool, true) => {
            quote! { #receiver.#field_name == ::core::option::Option::Some(#value) }
        }
        _ => quote! { false },
    }
}

/// Whether `GraphQLEntity` owns the composed complex object of this entity.
///
/// A `compose_complex_object` entity without readable relation fields has no
/// relation resolvers, so the entity derive mounts the generated `NodeId` and
/// `RecordVersion` itself and an optional `GraphQLRelations` derive stands down.
pub(crate) fn entity_owns_composed_object(
    legacy_graphql_complex: bool,
    entity_meta: &crate::entity::EntityMetadata,
    parsed_fields: &[crate::entity::ParsedField],
) -> bool {
    legacy_graphql_complex
        && entity_meta.compose_complex_object
        && !entity_meta.schema_only
        && !parsed_fields
            .iter()
            .any(|field| field.meta.is_relation && field.meta.graphql_readable())
}

/// The flattened object that `#[graphql_complex_object]` mounts.
///
/// `identity_names` are the generated identity fields among `fields`, which
/// handwritten composed resolvers must not shadow.
pub(crate) fn composed_object_tokens(
    input: &DeriveInput,
    fields: proc_macro2::TokenStream,
    identity_names: &[&'static str],
) -> proc_macro2::TokenStream {
    let struct_name = &input.ident;
    let entity_visibility = &input.vis;
    let relation_object = syn::Ident::new(
        &format!("{struct_name}GeneratedRelations"),
        struct_name.span(),
    );
    let relation_object_name = relation_object.to_string();
    quote! {
        #[doc(hidden)]
        #entity_visibility struct #relation_object<'a>(&'a #struct_name);

        impl<'a> ::std::ops::Deref for #relation_object<'a> {
            type Target = #struct_name;

            fn deref(&self) -> &Self::Target {
                self.0
            }
        }

        #[::graphql_orm::async_graphql::Object(name = #relation_object_name)]
        impl<'a> #relation_object<'a> {
            #fields
        }

        impl ::graphql_orm::graphql::orm::GeneratedRelationsObject for #struct_name {
            type Object<'a> = #relation_object<'a> where Self: 'a;

            const GENERATED_IDENTITY_FIELDS: &'static [&'static str] = &[#(#identity_names),*];

            fn generated_relations_object(&self) -> Self::Object<'_> {
                #relation_object(self)
            }
        }
    }
}

pub(crate) fn generate_graphql_relations(
    input: &DeriveInput,
) -> syn::Result<proc_macro2::TokenStream> {
    let struct_name = &input.ident;
    let entity_meta = parse_entity_metadata(&input.attrs)?;
    let resolver_auth_mode =
        resolver_auth_mode_tokens(entity_meta.auth.as_deref(), struct_name.span())?;
    let backend = resolve_backend(
        entity_meta.backend.as_ref(),
        struct_name.span(),
        "graphql_entity",
    )?;
    let backend_marker = backend_marker_tokens(backend);

    let data = match &input.data {
        Data::Struct(data) => data,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "GraphQLRelations can only be derived for structs",
            ));
        }
    };

    let fields = match &data.fields {
        Fields::Named(fields) => &fields.named,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "GraphQLRelations requires named fields",
            ));
        }
    };

    let graphql_rename_fields = entity_meta.graphql_rename_fields.as_deref();
    let serde_rename_all = entity_meta.serde_rename_all.as_deref();
    let legacy_graphql_complex = has_graphql_complex(&input.attrs)?;
    let parsed_fields = collect_parsed_fields(fields.iter())?;

    // Find primary key field
    let mut pk_field_name: Option<syn::Ident> = None;
    for parsed_field in &parsed_fields {
        if parsed_field.meta.is_primary_key {
            pk_field_name = Some(parsed_field.field.ident.clone().ok_or_else(|| {
                syn::Error::new_spanned(
                    &parsed_field.field,
                    "GraphQLRelations requires named fields",
                )
            })?);
            break;
        }
    }
    let pk_field = pk_field_name.unwrap_or_else(|| syn::Ident::new("id", struct_name.span()));

    // Collect relations
    let mut relations: Vec<RelationDef> = Vec::new();
    let mut relation_target_checks = Vec::new();

    for parsed_field in &parsed_fields {
        let field = &parsed_field.field;
        let meta = &parsed_field.meta;
        if !meta.is_relation
            || (!meta.graphql_readable() && meta.relation_hidden_source_keys.is_empty())
        {
            continue;
        }

        let field_name = field.ident.clone().ok_or_else(|| {
            syn::Error::new_spanned(field, "GraphQLRelations requires named fields")
        })?;
        let raw_rust_name = field_name.to_string();
        let rust_name = raw_rust_name
            .strip_prefix("r#")
            .unwrap_or(&raw_rust_name)
            .to_owned();
        let graphql_name = graphql_field_name(
            meta,
            &raw_rust_name,
            graphql_rename_fields,
            serde_rename_all,
        );

        let target_type = meta
            .relation_target
            .clone()
            .unwrap_or_else(|| "Unknown".to_string());
        let to_cols = meta.relation_to_fields.clone().unwrap_or_else(|| {
            vec![
                meta.relation_to
                    .clone()
                    .unwrap_or_else(|| "unknown_id".to_string()),
            ]
        });
        let from_cols = meta.relation_from_fields.clone().unwrap_or_else(|| {
            vec![
                meta.relation_from
                    .clone()
                    .unwrap_or_else(|| pk_field.to_string()),
            ]
        });
        if from_cols.len() != to_cols.len() {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "Relation '{}' has {} source key part(s) but {} target key part(s)",
                    rust_name,
                    from_cols.len(),
                    to_cols.len()
                ),
            ));
        }
        if from_cols.is_empty() {
            return Err(syn::Error::new_spanned(
                field,
                format!("Relation '{}' must define at least one key part", rust_name),
            ));
        }

        let key_disclosures =
            relation_key_disclosure_mask(meta, &parsed_fields, &from_cols, &to_cols)?;
        validate_graphql_relation_keys(
            backend,
            struct_name,
            field,
            meta,
            &parsed_fields,
            &from_cols,
            &to_cols,
            &key_disclosures,
            // A relation object is always a SimpleObject the host derives.
            &relation_certified_columns(
                backend,
                entity_meta.table_name.as_deref().unwrap_or("unknown"),
                &parsed_fields,
                true,
            ),
        )?;
        relation_target_checks.push(graphql_relation_target_checks(
            backend,
            struct_name,
            field,
            meta,
            &parsed_fields,
            &to_cols,
            &key_disclosures,
        )?);
        if !meta.graphql_readable() {
            continue;
        }
        let mut source_field_idents = Vec::with_capacity(from_cols.len());
        let mut source_kinds = Vec::with_capacity(from_cols.len());
        let mut source_optional = Vec::with_capacity(from_cols.len());
        for from_col in &from_cols {
            let source_field = parsed_fields
                .iter()
                .find(|parsed| {
                    parsed
                        .field
                        .ident
                        .as_ref()
                        .is_some_and(|ident| ident == from_col)
                })
                .ok_or_else(|| {
                    syn::Error::new_spanned(
                        field,
                        format!(
                            "Relation '{}' references unknown source field '{}' on '{}'",
                            rust_name, from_col, struct_name
                        ),
                    )
                })?;
            let source_field_ty = source_field.field.ty.clone();
            let (source_kind, source_is_option) =
                classify_relation_value_type(&source_field_ty).ok_or_else(|| {
                    syn::Error::new_spanned(
                        &source_field.field.ty,
                        format!(
                            "Unsupported relation source field type for '{}.{}': expected String/uuid/int/float/bool (optionals allowed)",
                            struct_name, from_col
                        ),
                    )
                })?;
            source_field_idents.push(source_field.field.ident.clone().ok_or_else(|| {
                syn::Error::new_spanned(
                    &source_field.field,
                    "GraphQLRelations requires named fields",
                )
            })?);
            source_kinds.push(source_kind);
            source_optional.push(source_is_option);
        }
        let is_multiple = meta.relation_multiple;
        let emits_foreign_key = meta.relation_emit_foreign_key.unwrap_or(!is_multiple);
        if (meta.relation_source_condition.is_some() || meta.relation_target_condition.is_some())
            && emits_foreign_key
        {
            return Err(syn::Error::new_spanned(
                field,
                "conditional relations require `emit_fk = false` because they do not describe an unconditional physical foreign key",
            ));
        }
        let source_condition = if let Some(condition) = &meta.relation_source_condition {
            let source_field = parsed_fields
                .iter()
                .find(|parsed| {
                    parsed
                        .field
                        .ident
                        .as_ref()
                        .is_some_and(|ident| ident == condition.member.as_str())
                })
                .ok_or_else(|| {
                    syn::Error::new_spanned(
                        field,
                        format!(
                            "Relation '{}' source condition references unknown field '{}' on '{}'",
                            rust_name, condition.member, struct_name
                        ),
                    )
                })?;
            if source_field.meta.is_relation || source_field.meta.skip_db {
                return Err(syn::Error::new_spanned(
                    &source_field.field,
                    "relation source conditions require a persisted scalar field",
                ));
            }
            let (kind, optional) = classify_relation_value_type(&source_field.field.ty).ok_or_else(
                || {
                    syn::Error::new_spanned(
                        &source_field.field.ty,
                        "relation source condition fields must be String/int/float/bool (optionals allowed)",
                    )
                },
            )?;
            if !condition_value_matches_kind(&condition.value, kind) {
                return Err(syn::Error::new_spanned(
                    field,
                    "relation source condition value does not match the source field type",
                ));
            }
            Some(ResolvedSourceCondition {
                field_name: source_field.field.ident.clone().expect("named field"),
                kind,
                optional,
                value: condition.value.clone(),
            })
        } else {
            None
        };
        let on_delete =
            relation_delete_policy_tokens(meta.relation_on_delete.as_deref(), field.span())?;
        let propagate_change = relation_change_propagation_tokens(
            meta.relation_propagate_change.as_deref(),
            field.span(),
        )?;

        relations.push(RelationDef {
            field_name,
            rust_name,
            read_policy: meta.read_policy.clone(),
            statically_readable: meta.read_policy.is_none()
                && relation_generated_output_is_statically_readable(
                    field,
                    meta,
                    &input.attrs,
                    false,
                ),
            graphql_name,
            description: meta
                .description
                .clone()
                // Relation parsing supplies a description or a generated fallback.
                .expect("relation descriptions are resolved during parsing"),
            target_type_str: target_type,
            target_span: meta.relation_target_span.unwrap_or_else(|| field.span()),
            source_columns: from_cols,
            fk_columns: to_cols,
            is_multiple,
            source_field_idents,
            source_kinds,
            source_optional,
            emit_foreign_key: emits_foreign_key,
            on_delete,
            propagate_change,
            source_condition,
            target_condition: meta.relation_target_condition.clone(),
            associate_by_match: key_disclosures.iter().any(|kind| kind.is_non_public()),
            key_disclosures,
        });
    }

    // Generate relation metadata
    let relation_metadata: Vec<_> = relations
        .iter()
        .map(|r| {
            let graphql_name = &r.graphql_name;
            let target_type = &r.target_type_str;
            let source_column = r
                .source_columns
                .first()
                // Relation construction requires matching nonempty source and target key lists.
                .expect("relation has source column");
            let target_column = r.fk_columns.first().expect("relation has target column");
            let source_columns = r.source_columns.iter().collect::<Vec<_>>();
            let target_columns = r.fk_columns.iter().collect::<Vec<_>>();
            let is_multiple = r.is_multiple;
            let emit_foreign_key = r.emit_foreign_key;
            let on_delete = &r.on_delete;
            let propagate_change = &r.propagate_change;
            let is_readable = r.statically_readable;
            let has_source_condition = r.source_condition.is_some();
            let has_target_condition = r.target_condition.is_some();
            let key_visibility = relation_key_visibility_tokens(&r.key_disclosures);
            quote! {
                ::graphql_orm::graphql::orm::RelationMetadata {
                    has_source_condition: #has_source_condition,
                    has_target_condition: #has_target_condition,
                    key_visibility: #key_visibility,
                    is_readable: #is_readable && _generated_output.contains(&#graphql_name),
                    field_name: #graphql_name,
                    target_type: #target_type,
                    source_column: #source_column,
                    target_column: #target_column,
                    source_columns: &[#(#source_columns),*],
                    target_columns: &[#(#target_columns),*],
                    is_multiple: #is_multiple,
                    emit_foreign_key: #emit_foreign_key,
                    on_delete: #on_delete,
                    propagate_change: #propagate_change,
                    search_fields: ::core::option::Option::None,
                }
            }
        })
        .collect();

    // Generate ComplexObject resolver methods for relations with filtering/sorting/pagination
    //
    // Strategy:
    // - When NO filter/sort/pagination args provided: Use DataLoader for batching (N+1 free)
    // - When args ARE provided: Use direct database query (supports full SQL filtering)
    //
    // This gives optimal performance for simple relation traversal while keeping
    // full filter/sort/pagination support for complex queries.
    let relation_resolvers: Vec<_> = relations
        .iter()
        .map(|r| -> syn::Result<proc_macro2::TokenStream> {
        let field_name = &r.field_name;
        let rust_name = &r.rust_name;
        let graphql_name = &r.graphql_name;
        let is_multiple = r.is_multiple;
        let parent_read_policy = match &entity_meta.read_policy {
            Some(policy) => quote! { ::core::option::Option::Some(#policy) },
            None => quote! { ::core::option::Option::None },
        };
        let relation_read_policy = match &r.read_policy {
            Some(policy) => quote! { ::core::option::Option::Some(#policy) },
            None => quote! { ::core::option::Option::None },
        };
        // The record the relation field's read decision is asked about.
        let record = if legacy_graphql_complex && entity_meta.compose_complex_object {
            quote! { &**self }
        } else {
            quote! { self }
        };
        let relation_loader_identity = format!("{struct_name}::{graphql_name}");
        let description = &r.description;
        let fk_columns_sql = r
            .fk_columns
            .iter()
            .map(|column| backend_render_identifier_path(backend, column))
            .collect::<Vec<_>>();
        let source_fields = &r.source_field_idents;
        let source_kinds = &r.source_kinds;
        let source_optional = &r.source_optional;
        let source_condition = source_condition_tokens(r.source_condition.as_ref(), quote! { self });
        let key_part_kind_tokens = source_kinds
            .iter()
            .copied()
            .map(relation_key_part_kind_tokens)
            .collect::<Vec<_>>();

        let source_value_bindings = source_fields
            .iter()
            .zip(source_kinds.iter())
            .zip(source_optional.iter())
            .map(|((source_field, source_kind), source_is_option)| {
                let sql_value_expr = match source_kind {
                    RelationValueKind::String => quote! { ::graphql_orm::graphql::orm::SqlValue::String(value.clone()) },
                    RelationValueKind::Uuid => quote! { ::graphql_orm::graphql::orm::SqlValue::Uuid(*value) },
                    RelationValueKind::Int => quote! { ::graphql_orm::graphql::orm::SqlValue::Int(*value as i64) },
                    RelationValueKind::Float => quote! { ::graphql_orm::graphql::orm::SqlValue::Float((*value).into()) },
                    RelationValueKind::Bool => quote! { ::graphql_orm::graphql::orm::SqlValue::Bool(*value) },
                };
                let key_part_expr = match source_kind {
                    RelationValueKind::String => quote! { value.clone() },
                    RelationValueKind::Uuid => quote! { value.to_string() },
                    _ => quote! { value.to_string() },
                };
                let value = if *source_is_option {
                    quote! { self.#source_field.as_ref()? }
                } else {
                    quote! { &self.#source_field }
                };
                quote! {
                    let value = #value;
                    key.push(#key_part_expr, #sql_value_expr);
                }
            })
            .collect::<Vec<_>>();

        // Generate type name strings for use in fully-qualified paths
        let target_type_str = &r.target_type_str;
        let target_type = relation_target_ident(target_type_str, r.target_span)?;
        let argument_contract = GeneratedRelationshipArgumentContract::to_many(&target_type);
        let where_arg_name = argument_contract.where_name();
        let order_by_arg_name = argument_contract.order_by_name();
        let page_arg_name = argument_contract.page_name();
        let where_rust_type = argument_contract.where_rust_type();
        let order_by_rust_type = argument_contract.order_by_rust_type();
        let page_rust_type = argument_contract.page_rust_type();
        let connection_type = quote::format_ident!("{}Connection", target_type);
        let edge_type = quote::format_ident!("{}Edge", target_type);
        let list_relation_complexity = crate::relation_object::TO_MANY_COMPLEXITY;
        let single_relation_complexity = crate::relation_object::TO_ONE_COMPLEXITY;
        let target_condition = match &r.target_condition {
            Some(condition) => {
                let column = backend_render_identifier_path(backend, &condition.member);
                let value = condition_sql_value_tokens(&condition.value);
                quote! { ::core::option::Option::Some((#column, #value)) }
            }
            None => quote! { ::core::option::Option::None },
        };
        // A source key with a null part relates nothing.
        let source_key = if source_optional.iter().any(|is_option| *is_option) {
            quote! {
                (|| {
                    let mut key = ::graphql_orm::__private::relation_read::RelationSourceKey::default();
                    #(#source_value_bindings)*
                    ::core::option::Option::Some(key)
                })()
            }
        } else {
            quote! {{
                let mut key = ::graphql_orm::__private::relation_read::RelationSourceKey::default();
                #(#source_value_bindings)*
                ::core::option::Option::Some(key)
            }}
        };
        // Relations with a server-only key associate batched rows by the
        // database's match of the complete tuple, never by key text.
        let associate_by_match = r.associate_by_match;
        let relation_declaration = quote! {
            static RELATION: ::graphql_orm::__private::relation_read::GeneratedRelation =
                ::graphql_orm::__private::relation_read::GeneratedRelation {
                    source: stringify!(#struct_name),
                    source_read_policy: #parent_read_policy,
                    name: #graphql_name,
                    rust_name: #rust_name,
                    read_policy: #relation_read_policy,
                    multiple: #is_multiple,
                    loader_identity: #relation_loader_identity,
                    key_columns: &[#(#fk_columns_sql),*],
                    key_kinds: &[#(#key_part_kind_tokens),*],
                    associate_by_match: #associate_by_match,
                };
        };
        let authorize = quote! {
            ::graphql_orm::__private::relation_read::AuthorizedRelation::<#target_type, #backend_marker>::authorize(
                ctx, &RELATION, #record,
            ).await?
        };

        if r.is_multiple {
            // One-to-many relation with smart batching
            Ok(quote! {
                #[doc = #description]
                #[graphql(name = #graphql_name, complexity = #list_relation_complexity)]
                async fn #field_name(
                    &self,
                    ctx: &::graphql_orm::async_graphql::Context<'_>,
                    #[graphql(name = #where_arg_name)] where_input: #where_rust_type,
                    #[graphql(name = #order_by_arg_name)] order_by: #order_by_rust_type,
                    #[graphql(name = #page_arg_name)] page: #page_rust_type,
                ) -> ::graphql_orm::async_graphql::Result<#connection_type> {
                    ::graphql_orm::graphql::input_validation::require_generated_input_validation(ctx)?;
                    use ::graphql_orm::graphql::orm::DatabaseFilter as _;
                    #relation_declaration
                    let _auth_subject = ::graphql_orm::graphql::auth::enforce_resolver_auth(ctx, #resolver_auth_mode)?;
                    let page = if #source_condition {
                        let relation = #authorize;
                        let mut where_input = where_input;
                        if let ::core::option::Option::Some(filter) = where_input.as_mut() {
                            filter.__gom_prepare_policy_clock(ctx)?;
                            filter
                                .validate()
                                .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
                        }
                        // Relation count ordering on the target is authorized
                        // against its own target's access and SQL visibility.
                        let mut order_by = order_by;
                        if let ::core::option::Option::Some(order) = order_by.as_mut() {
                            order.__gom_prepare_read(ctx, &mut ::graphql_orm::graphql::orm::RelationFilterBudget::new()).await?;
                        }
                        relation.load_many(ctx, #source_key, #target_condition, where_input, order_by, page).await?
                    } else {
                        ::graphql_orm::__private::relation_read::RelationPage::empty()
                    };
                    let (edges, page_info) = page.into_connection(|cursor, node| #edge_type { cursor, node });
                    ::core::result::Result::Ok(#connection_type { edges, page_info })
                }
            })
        } else {
            // Single relation (many-to-one) - uses DataLoader when the source key supports it
            Ok(quote! {
                #[doc = #description]
                #[graphql(name = #graphql_name, complexity = #single_relation_complexity)]
                async fn #field_name(
                    &self,
                    ctx: &::graphql_orm::async_graphql::Context<'_>,
                ) -> ::graphql_orm::async_graphql::Result<::core::option::Option<#target_type>> {
                    #relation_declaration
                    let _auth_subject = ::graphql_orm::graphql::auth::enforce_resolver_auth(ctx, #resolver_auth_mode)?;
                    if !(#source_condition) {
                        return ::core::result::Result::Ok(::core::option::Option::None);
                    }
                    #authorize.load_one(ctx, #source_key, #target_condition).await
                }
            })
        }
    })
    .collect::<syn::Result<Vec<_>>>()?;

    let struct_name_str = struct_name.to_string();
    let has_relations = !relations.is_empty();

    let (identity_fields, identity_names) = if legacy_graphql_complex
        && !entity_owns_composed_object(legacy_graphql_complex, &entity_meta, &parsed_fields)
        && (entity_meta.node_id.is_some()
            || parsed_fields.iter().any(|field| field.meta.managed_version))
    {
        crate::entity::generate_complex_identity_fields(input)?
    } else {
        (quote! {}, Vec::new())
    };
    let identity_witness = if !identity_fields.is_empty() {
        quote! {
            impl ::graphql_orm::graphql::orm::GeneratedComplexIdentityFields for #struct_name {}
        }
    } else {
        quote! {}
    };
    let complex_object_impl = if has_relations || !identity_fields.is_empty() {
        if legacy_graphql_complex && entity_meta.compose_complex_object {
            composed_object_tokens(
                input,
                quote! {
                    #identity_fields
                    #(#relation_resolvers)*
                },
                &identity_names,
            )
        } else if legacy_graphql_complex {
            quote! {
                #[::graphql_orm::async_graphql::ComplexObject]
                impl #struct_name {
                    #identity_fields
                    #(#relation_resolvers)*
                }
            }
        } else if entity_meta.schema_only {
            // A schema-only entity has no generated object, so the relation
            // resolvers are the only fields of its GraphQL object.
            quote! {
                #[::graphql_orm::async_graphql::Object(extends)]
                impl #struct_name {
                    #(#relation_resolvers)*
                }
            }
        } else {
            // `GraphQLEntity` always emits `#[Object]` for this type, so a second
            // object implementation can only produce conflicting `OutputType`,
            // `ContainerType` and `ObjectType` implementations. Say what to
            // declare instead of letting those surface.
            return Err(syn::Error::new(
                struct_name.span(),
                format!(
                    "GraphQLRelations needs a complex object: `{struct_name}` has generated relation fields, but the generated GraphQL object of GraphQLEntity cannot also carry them. \
                     Derive `async_graphql::SimpleObject` and add `#[graphql(complex)]` (with `#[graphql(skip)]` on each relation field); \
                     GraphQLRelations then adds the relation fields, and `NodeId` and `RecordVersion` when declared, to that object. \
                     For an entity with no GraphQL object, set `schema_only = true` in `#[graphql_entity(...)]`."
                ),
            ));
        }
    } else {
        quote! {}
    };

    // Only exposed output can own implementation skips. A composed wrapper
    // publishes its fields separately; graphql_complex_object proves mounting.
    let output_witness = if !complex_object_impl.is_empty() {
        let fields = relations.iter().map(|r| &r.graphql_name);
        // A `SimpleObject` derive on the same struct may serve a getter under
        // a relation's name, for a relation field without `#[graphql(skip)]`
        // or through a rename. Which definition the schema then serves is
        // async-graphql's choice, so such a relation is not reported as a
        // mounted generated resolver.
        let getters = legacy_graphql_complex
            .then(|| simple_object_getter_names(&parsed_fields, graphql_rename_fields));
        let is_shadowed = |name: &String| match &getters {
            None => false,
            Some(None) => true,
            Some(Some(names)) => names.contains(name),
        };
        let shadowed = relations
            .iter()
            .map(|r| &r.graphql_name)
            .filter(|name| is_shadowed(name));
        let mounted = relations
            .iter()
            .map(|r| &r.graphql_name)
            .filter(|name| !is_shadowed(name));
        let exposed = if !entity_meta.compose_complex_object {
            quote! {
                #[doc(hidden)]
                pub const __GOM_EXPOSED_RELATION_FIELDS: &'static [&'static str] =
                    Self::__GOM_GENERATED_RELATION_FIELDS;

                #[doc(hidden)]
                pub fn __gom_exposed_relation_fields() -> &'static [&'static str] {
                    Self::__GOM_EXPOSED_RELATION_FIELDS
                }

                /// Relation fields whose generated resolver this object
                /// mounts and no `SimpleObject` getter shadows. Unlike the
                /// exposure witness above, this proves mounting only, not
                /// unrestricted output eligibility.
                #[doc(hidden)]
                pub fn __gom_mounted_relation_fields() -> &'static [&'static str] {
                    &[#(#mounted),*]
                }
            }
        } else {
            quote! {}
        };
        quote! {
            #[doc(hidden)]
            pub const __GOM_GENERATED_RELATION_FIELDS: &'static [&'static str] = &[#(#fields),*];

            #[doc(hidden)]
            pub fn __gom_generated_relation_fields() -> &'static [&'static str] {
                Self::__GOM_GENERATED_RELATION_FIELDS
            }

            /// Generated relation fields that a `SimpleObject` getter of the
            /// same name may shadow.
            #[doc(hidden)]
            pub fn __gom_shadowed_relation_fields() -> &'static [&'static str] {
                &[#(#shadowed),*]
            }
            #exposed
        }
    } else {
        quote! {}
    };

    Ok(quote! {
        #(#relation_target_checks)*
        #identity_witness

        impl #struct_name {
            #output_witness

            fn __gom_selection_contains(
                selection: &[::graphql_orm::async_graphql::context::SelectionField<'_>],
                target: &str,
            ) -> bool {
                selection.iter().any(|field| {
                    field.name() == target
                        || {
                            let children = field.selection_set().collect::<::std::vec::Vec<_>>();
                            Self::__gom_selection_contains(&children, target)
                        }
                })
            }

            fn __gom_selected_field_has_arguments(
                selection: &[::graphql_orm::async_graphql::context::SelectionField<'_>],
                target: &str,
            ) -> bool {
                selection.iter().any(|field| {
                    if field.name() == target {
                        field.arguments().map(|arguments| !arguments.is_empty()).unwrap_or(false)
                    } else {
                        let children = field.selection_set().collect::<::std::vec::Vec<_>>();
                        if children.is_empty() {
                            false
                        } else {
                            Self::__gom_selected_field_has_arguments(&children, target)
                        }
                    }
                })
            }

            /// Get relation metadata for look_ahead traversal
            pub fn relation_metadata() -> &'static [::graphql_orm::graphql::orm::RelationMetadata] {
                #[allow(dead_code)]
                trait OutputFallback {
                    fn __gom_exposed_relation_fields() -> &'static [&'static str] { &[] }
                }
                impl<T> OutputFallback for T {}
                static RELATIONS: ::std::sync::OnceLock<::std::boxed::Box<[::graphql_orm::graphql::orm::RelationMetadata]>> =
                    ::std::sync::OnceLock::new();
                RELATIONS.get_or_init(|| {
                    let _generated_output = #struct_name::__gom_exposed_relation_fields();
                    ::std::vec![#(#relation_metadata),*].into_boxed_slice()
                })
            }

            /// Get entity name for relation registry
            pub fn entity_name() -> &'static str {
                #struct_name_str
            }
        }

        #complex_object_impl
    })
}

/// The GraphQL names a `SimpleObject` derive on this struct serves for the
/// struct's own fields, or `None` when they cannot be known here.
///
/// A `#[graphql(flatten)]` field serves the fields of another type, which
/// this derive cannot see; a `#[graphql(derived(...))]` entry serves a
/// further getter under its own name, even beside a skipped base field; and
/// an attribute this function cannot read may rename or hide a field. Each
/// gives `None`, and the caller then treats every relation as possibly
/// shadowed.
fn simple_object_getter_names(
    fields: &[crate::entity::ParsedField],
    rename_fields: Option<&str>,
) -> Option<std::collections::BTreeSet<String>> {
    let mut names = std::collections::BTreeSet::new();
    for parsed in fields {
        let mut skipped = false;
        for attr in parsed
            .field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("graphql"))
        {
            let options = attr
                .parse_args_with(
                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                )
                .ok()?;
            for option in &options {
                let enabled = match option {
                    syn::Meta::Path(_) => true,
                    syn::Meta::NameValue(value) => matches!(
                        &value.value,
                        syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Bool(flag), .. }) if flag.value
                    ),
                    syn::Meta::List(_) => false,
                };
                let path = option.path();
                if path.is_ident("flatten") || path.is_ident("derived") {
                    // `flatten = false` is not accepted by async-graphql, and
                    // a derived getter is served whatever the base field is.
                    return None;
                }
                skipped |= enabled && (path.is_ident("skip") || path.is_ident("skip_output"));
            }
        }
        if skipped {
            continue;
        }
        let rust_name = parsed.field.ident.as_ref()?.to_string();
        let rust_name = rust_name.strip_prefix("r#").unwrap_or(&rust_name);
        names.insert(
            parsed
                .meta
                .graphql_name
                .clone()
                .unwrap_or_else(|| crate::naming::async_graphql_rename(rust_name, rename_fields)),
        );
    }
    Some(names)
}

#[cfg(test)]
mod object_visibility_tests {
    use super::*;

    fn getters(fields: &str, rename_fields: Option<&str>) -> Option<Vec<String>> {
        let input: DeriveInput = syn::parse_str(&format!("struct Record {{ {fields} }}")).unwrap();
        let syn::Data::Struct(data) = &input.data else {
            unreachable!()
        };
        let parsed = collect_parsed_fields(data.fields.iter()).unwrap();
        simple_object_getter_names(&parsed, rename_fields).map(|names| names.into_iter().collect())
    }

    #[test]
    fn simple_object_getter_names_follow_skips_and_renames() {
        let fields = r#"
            id: String,
            owner_id: String,
            #[graphql(skip)]
            hidden: String,
            #[graphql(skip = false)]
            shown: String,
            #[graphql(skip_output)]
            input_only: String,
            #[graphql(name = "Renamed")]
            original: String,
        "#;
        assert_eq!(
            getters(fields, None).unwrap(),
            ["Renamed", "id", "ownerId", "shown"]
        );
        assert_eq!(
            getters(fields, Some("PascalCase")).unwrap(),
            ["Id", "OwnerId", "Renamed", "Shown"]
        );
        // A flattened field serves names this derive cannot see.
        assert_eq!(
            getters("id: String, #[graphql(flatten)] more: More,", None),
            None
        );
        // A derived getter is served under its own name, also when the base
        // field is skipped.
        for derived in [
            r#"#[graphql(derived(name = "other", into = "String"))] base: String,"#,
            r#"#[graphql(skip, owned, derived(name = "other", into = "String"))] base: String,"#,
            r#"#[graphql(derived(name = "a", into = "String"), derived(name = "b", into = "String"))] base: String,"#,
        ] {
            assert_eq!(
                getters(&format!("id: String, {derived}"), None),
                None,
                "{derived}"
            );
        }
    }

    /// A relation whose name a `SimpleObject` getter also serves is not in
    /// the mount witness; with a flattened field, none is.
    #[test]
    fn shadowed_relations_are_left_out_of_the_mount_witness() {
        let witness = |fields: &str| {
            let backend = crate::backend::enabled_backends()[0].name();
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql(complex)]
                #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                struct Record {{
                    #[primary_key]
                    id: String,
                    {fields}
                }}
            "#
            ))
            .unwrap();
            let generated = generate_graphql_relations(&input).unwrap().to_string();
            let start = generated
                .find("fn __gom_mounted_relation_fields")
                .expect("mount witness");
            let body = &generated[start..];
            body[..body.find('}').unwrap()].to_owned()
        };
        let relation = r#"#[relation(target = "Target", from = "id", to = "id", emit_fk = false)]"#;
        let skipped = witness(&format!(
            "#[graphql(skip)] {relation} kept: Option<Target>,"
        ));
        assert!(skipped.contains("\"kept\""), "{skipped}");

        let both = witness(&format!(
            "#[graphql(skip)] {relation} kept: Option<Target>, {relation} shadowed: Option<Target>,"
        ));
        assert!(
            both.contains("\"kept\"") && !both.contains("\"shadowed\""),
            "{both}"
        );

        let renamed = witness(&format!(
            "#[graphql(skip)] {relation} kept: Option<Target>, #[graphql(name = \"kept\")] other: String,"
        ));
        assert!(!renamed.contains("\"kept\""), "{renamed}");

        let flattened = witness(&format!(
            "#[graphql(skip)] {relation} kept: Option<Target>, #[graphql(flatten)] #[skip_db] more: More,"
        ));
        assert!(!flattened.contains("\"kept\""), "{flattened}");

        let derived = witness(&format!(
            "#[graphql(skip)] {relation} kept: Option<Target>, #[graphql(skip, owned, derived(name = \"kept\", into = \"String\"))] label: String,"
        ));
        assert!(!derived.contains("\"kept\""), "{derived}");
    }

    #[test]
    fn input_only_relations_do_not_regenerate_skipped_getters() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql(complex)]
                #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                struct Record {{
                    #[primary_key]
                    id: String,
                    #[input_only]
                    #[graphql(skip)]
                    #[relation(target = "Target", from = "id", to = "id", emit_fk = false)]
                    hidden_relation: Option<Target>,
                }}
            "#
            ))
            .unwrap();
            let generated = generate_graphql_relations(&input).unwrap().to_string();
            assert!(!generated.contains("async fn hidden_relation"));
        }
    }

    #[test]
    fn graphql_relations_refuse_server_only_key_foreign_keys() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            for (extra_opts, field_ty, expected) in [
                (
                    "",
                    "Option<Target>",
                    "to-one relations with server_only_key require `emit_fk = false`",
                ),
                (
                    ", emit_fk = true",
                    "Option<Target>",
                    "to-one relations with server_only_key require `emit_fk = false`",
                ),
                (
                    ", multiple, emit_fk = true",
                    "Vec<Target>",
                    "relations with server_only_key cannot set `emit_fk = true`",
                ),
            ] {
                let input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    #[graphql(complex)]
                    #[graphql_entity(backend = "{backend}", table = "sources", plural = "Sources")]
                    struct Source {{
                        #[primary_key]
                        id: i32,
                        target_id: i32,
                        #[graphql(skip)]
                        #[graphql_orm(private)]
                        partition: i32,
                        #[graphql(skip)]
                        #[relation(
                            target = "Target",
                            from = ["target_id", "partition"],
                            to = ["id", "partition"],
                            server_only_key(from = "partition", to = "partition")
                            {extra_opts}
                        )]
                        target: {field_ty},
                    }}
                    "#
                ))
                .unwrap();
                let error = generate_graphql_relations(&input)
                    .expect_err("GraphQLRelations must refuse server_only_key with emit_fk");
                assert!(
                    error.to_string().contains(expected),
                    "{backend} ({extra_opts}): {error}"
                );
            }

            let ok_input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql(complex)]
                #[graphql_entity(backend = "{backend}", table = "sources", plural = "Sources")]
                struct Source {{
                    #[primary_key]
                    id: i32,
                    target_id: i32,
                    #[graphql(skip)]
                    #[graphql_orm(private)]
                    partition: i32,
                    #[graphql(skip)]
                    #[relation(
                        target = "Target",
                        from = ["target_id", "partition"],
                        to = ["id", "partition"],
                        server_only_key(from = "partition", to = "partition"),
                        emit_fk = false
                    )]
                    target: Option<Target>,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_relations(&ok_input).unwrap().to_string();
            let relation = generated.split("RelationMetadata {").nth(1).unwrap();
            assert!(
                relation.contains("RelationKeyVisibility :: Public")
                    && relation.contains("RelationKeyVisibility :: ServerOnly"),
                "{backend}: {relation}"
            );

            let internal_input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql(complex)]
                #[graphql_entity(backend = "{backend}", table = "sources", plural = "Sources")]
                struct Source {{
                    #[primary_key]
                    id: i32,
                    target_id: i32,
                    #[graphql(skip)]
                    #[graphql_orm(private)]
                    binding: i32,
                    #[graphql(skip)]
                    #[relation(
                        target = "Target",
                        from = ["target_id", "binding"],
                        to = ["id", "binding"],
                        internal_key(from = "binding", to = "binding", side = "source"),
                        emit_fk = false
                    )]
                    target: Option<Target>,
                }}
                "#
            ))
            .unwrap();
            let internal_generated = generate_graphql_relations(&internal_input)
                .unwrap()
                .to_string();
            let internal_relation = internal_generated
                .split("RelationMetadata {")
                .nth(1)
                .unwrap();
            assert!(
                internal_relation.contains("RelationKeyVisibility :: Public")
                    && internal_relation.contains("RelationKeyVisibility :: Internal")
                    && !internal_relation.contains("RelationKeyVisibility :: ServerOnly"),
                "{backend} internal_key: {internal_relation}"
            );
        }
    }
}
