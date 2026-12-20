use super::authorization::FixedOperationAuthorization;
use super::nested_create;
use super::primary_key::PrimaryKeyField;
use super::queries;
use crate::entity::{EntityMetadata, is_option_type, parse_field_metadata};
use crate::naming::{GraphqlNameCase, apply_graphql_case};
use quote::quote;
use std::collections::HashMap;
use syn::{DeriveInput, Field};

pub(super) fn validate_operation_disable_flags(
    input: &DeriveInput,
    entity_meta: &EntityMetadata,
    operation_authorizations: &HashMap<String, FixedOperationAuthorization>,
) -> syn::Result<(bool, bool, bool, bool)> {
    let queries_disabled = entity_meta
        .queries
        .as_ref()
        .filter(|setting| !setting.value);
    let mutations_disabled = entity_meta
        .mutations
        .as_ref()
        .filter(|setting| !setting.value);
    let subscriptions_disabled = entity_meta
        .subscriptions
        .as_ref()
        .filter(|setting| !setting.value);
    if let Some(setting) = queries_disabled
        && (entity_meta.query_shapes.is_some()
            || entity_meta.aggregate
            || entity_meta.aggregate_source
            || !entity_meta.federation_keys.is_empty()
            || entity_meta.node_id.is_some()
            || ["list", "single_read", "keyset_list", "search"]
                .into_iter()
                .any(|category| operation_authorizations.contains_key(category)))
    {
        return Err(syn::Error::new(
            setting.span(),
            "queries = false conflicts with query_shapes, aggregate, federation_key, node_id, or query operation authorization",
        ));
    }
    if let Some(setting) = mutations_disabled
        && (entity_meta.mutation_shapes.is_some()
            || entity_meta.dependent_deletes
            || !entity_meta.ai_mutations.is_empty()
            || [
                "create",
                "upsert",
                "update",
                "update_many",
                "delete",
                "delete_many",
            ]
            .into_iter()
            .any(|category| operation_authorizations.contains_key(category)))
    {
        return Err(syn::Error::new(
            setting.span(),
            "mutations = false conflicts with mutation_shapes, dependent_deletes, AI mutation policies, or mutation operation authorization",
        ));
    }
    if let Some(setting) = subscriptions_disabled
        && (entity_meta.changed_started || operation_authorizations.contains_key("subscription"))
    {
        return Err(syn::Error::new(
            setting.span(),
            "subscriptions = false conflicts with changed_started or subscription operation authorization",
        ));
    }
    if let Some(span) = entity_meta.changed_source_companion
        && subscriptions_disabled.is_some()
    {
        return Err(syn::Error::new(
            span,
            "changed_source = \"companion\" cannot be combined with `subscriptions = false`: companion projections require subscriptions to be enabled",
        ));
    }

    if let Some(span) = entity_meta.changed_replay
        && (!entity_meta.changed_started
            || crate::entity::has_repository_entity_attribute(&input.attrs))
    {
        return Err(syn::Error::new(
            span,
            "changed_replay requires a GraphQL entity with changed_started = true",
        ));
    }
    let changed_replay = entity_meta.changed_replay.is_some();
    Ok((
        queries_disabled.is_some(),
        mutations_disabled.is_some(),
        subscriptions_disabled.is_some(),
        changed_replay,
    ))
}

pub(super) fn validate_repository_mutations_fields(
    struct_name: &syn::Ident,
    entity_meta: &EntityMetadata,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
) -> syn::Result<()> {
    // Inspect the declared keys before `collect_primary_key_fields` drops
    // relation and skipped fields: a skipped key component would otherwise
    // vanish from the composite key, or collapse a two-key entity into
    // single-key writes addressed by the remaining field (#1617).
    let mutation_shapes = entity_meta.mutation_shapes.is_some();
    if !entity_meta.repository_mutations && !mutation_shapes {
        return Ok(());
    }
    let mut declared_keys = Vec::new();
    for field in fields {
        let metadata = parse_field_metadata(field)?;
        if metadata.is_primary_key {
            declared_keys.push((field, metadata));
        }
    }
    if entity_meta.repository_mutations && declared_keys.len() < 2 {
        return Err(syn::Error::new_spanned(
            struct_name,
            "repository_mutations requires a complete declared composite primary key",
        ));
    }
    if declared_keys.len() < 2 {
        return Ok(());
    }
    let key_requirement_label = if entity_meta.repository_mutations {
        "repository mutation"
    } else {
        "composite GraphQL mutation"
    };
    for (field, metadata) in declared_keys {
        if metadata.is_relation || metadata.skip_db {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "{key_requirement_label} primary-key fields must be persisted scalar fields, not relations or skipped fields"
                ),
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn validate_entity_write_modes(
    input: &DeriveInput,
    struct_name: &syn::Ident,
    struct_name_str: &str,
    entity_meta: &EntityMetadata,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    primary_key_fields: &[PrimaryKeyField],
    has_composite_primary_key: bool,
    composite_graphql_writes: bool,
    backend_writable: bool,
    schema_policy_read_only: bool,
) -> syn::Result<bool> {
    if !crate::entity::has_repository_entity_attribute(&input.attrs) {
        for key in primary_key_fields {
            if !key.meta.graphql_readable() {
                return Err(syn::Error::new_spanned(
                    &key.field_name,
                    "generated Changed events disclose primary keys. Remove private/input_only, #[graphql(skip)] and #[graphql(skip_output)] and set read = true on every key. Use #[graphql_orm(skip_input)] for input exclusion only, or omit GraphQLOperations/use RepositoryEntity for private persistence",
                ));
            }
        }
    }
    if let Some(span) = entity_meta.key_only_deletes {
        // A key-only event releases the key with no row to check a field
        // policy against, so every key field must be one a subscriber may
        // read on a change event with nothing but field read access.
        let refusal = primary_key_fields.iter().find_map(|key| {
            if key.meta.read_policy.is_some() {
                Some((
                    key,
                    "a read_policy",
                    "this primary-key field declares a read_policy",
                ))
            } else if !key.meta.subscribe {
                Some((
                    key,
                    "`subscribe = false`",
                    "this primary-key field is excluded from change events",
                ))
            } else if key.meta.graphql_skip {
                Some((
                    key,
                    "`graphql(skip)`, even `skip = false`",
                    "remove #[graphql(skip = false)] and use #[graphql_orm(skip_input)] for input exclusion only",
                ))
            } else if !key.meta.graphql_readable() {
                Some((
                    key,
                    "an unreadable key",
                    "this primary-key field is not GraphQL-readable",
                ))
            } else {
                None
            }
        });
        if let Some((key, cause, detail)) = refusal {
            let mut error = syn::Error::new(
                span,
                format!(
                    "key_only_deletes cannot be combined with {cause} on a primary-key field: a key-only DELETED event would release the key without evaluating that restriction"
                ),
            );
            error.combine(syn::Error::new_spanned(&key.field_name, detail));
            return Err(error);
        }
    }
    if let Some(span) = entity_meta.changed_source_companion {
        if !schema_policy_read_only {
            return Err(syn::Error::new(
                span,
                "changed_source = \"companion\" requires `schema_policy = \"external_read_only\"`",
            ));
        }
        if let Some(key_only_span) = entity_meta.key_only_deletes {
            let mut error = syn::Error::new(
                span,
                "changed_source = \"companion\" cannot be combined with `key_only_deletes`: companion projections suppress direct delete events to avoid existence oracles",
            );
            error.combine(syn::Error::new(
                key_only_span,
                "remove `key_only_deletes` from companion projections",
            ));
            return Err(error);
        }
    }
    if entity_meta.append_only && schema_policy_read_only {
        return Err(syn::Error::new_spanned(
            struct_name,
            "append_only cannot be combined with a read-only schema policy; creates require a writable schema policy",
        ));
    }
    if entity_meta.append_only && has_composite_primary_key {
        for key in primary_key_fields {
            if is_option_type(&key.field_type)
                || !key.meta.write
                || key
                    .meta
                    .auto_generated
                    .is_some_and(crate::entity::AutoGeneratedMode::is_generated)
            {
                return Err(syn::Error::new_spanned(
                    &key.field_name,
                    "append_only composite primary keys require non-nullable, host-supplied writable components (auto_generated = false)",
                ));
            }
        }
    }
    // Composite GraphQL writes (#1617) run on the composite repository
    // machinery, so they carry its key requirements and generate its writes.
    let composite_repository_mutations =
        has_composite_primary_key && (entity_meta.repository_mutations || composite_graphql_writes);
    if let Some(span) = entity_meta.changed_companions_span {
        if schema_policy_read_only || !backend_writable {
            return Err(syn::Error::new(
                span,
                "changed_companions requires a writable entity; read-only entities have no generated write paths",
            ));
        }
        if has_composite_primary_key && !entity_meta.append_only && !composite_repository_mutations
        {
            return Err(syn::Error::new(
                span,
                "changed_companions on a composite-key entity requires append_only = true, repository_mutations = true, or composite mutation_shapes",
            ));
        }
    }
    let key_requirement_label = if entity_meta.repository_mutations {
        "repository mutation"
    } else {
        "composite GraphQL mutation"
    };
    if entity_meta.retention_policy.is_some() && (!backend_writable || schema_policy_read_only) {
        return Err(syn::Error::new_spanned(
            struct_name,
            "retention_purge requires a managed writable sqlite or postgres entity",
        ));
    }
    if entity_meta.retention_policy.is_some() {
        for field in fields {
            let field_meta = parse_field_metadata(field)?;
            if field_meta.is_relation
                && field_meta.relation_target.as_deref() == Some(struct_name_str)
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
    if entity_meta.repository_mutations && !has_composite_primary_key {
        return Err(syn::Error::new_spanned(
            struct_name,
            "repository_mutations is only needed for composite-primary-key entities",
        ));
    }
    if composite_repository_mutations {
        if !backend_writable {
            return Err(syn::Error::new_spanned(
                struct_name,
                "MSSQL repository_mutations require schema_policy = \"external_writable\"",
            ));
        }
        if schema_policy_read_only || entity_meta.append_only {
            return Err(syn::Error::new_spanned(
                struct_name,
                "repository_mutations conflict with read-only or append-only entity mode",
            ));
        }
        for key in primary_key_fields {
            if is_option_type(&key.field_type) {
                return Err(syn::Error::new_spanned(
                    &key.field_type,
                    format!("{key_requirement_label} primary-key fields must be non-nullable"),
                ));
            }
            if !key.meta.write
                || key
                    .meta
                    .auto_generated
                    .is_some_and(crate::entity::AutoGeneratedMode::is_generated)
            {
                return Err(syn::Error::new_spanned(
                    &key.field_name,
                    format!(
                        "{key_requirement_label} primary-key fields must be host-supplied writable fields"
                    ),
                ));
            }
        }
    }
    Ok(composite_repository_mutations)
}

pub(super) struct MutationShapesValidationInput<'a> {
    pub(super) struct_name: &'a syn::Ident,
    pub(super) entity_meta: &'a EntityMetadata,
    pub(super) fields: &'a syn::punctuated::Punctuated<Field, syn::token::Comma>,
    pub(super) operation_authorizations: &'a HashMap<String, FixedOperationAuthorization>,
    pub(super) has_search: bool,
    pub(super) keyset_parts: Option<&'a [queries::KeysetPart]>,
    pub(super) graphql_create_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) graphql_update_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) supports_nested_create: bool,
    pub(super) generates_standard_write_surface: bool,
    /// A writable composite-key entity that opted into generated GraphQL
    /// writes with `mutation_shapes` (#1617).
    pub(super) composite_graphql_writes: bool,
    pub(super) mutations_disabled: bool,
    pub(super) has_notify_handler: bool,
    pub(super) nested_create: &'a nested_create::Declaration,
    pub(super) nested_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) graphql_upsert_enabled: bool,
    pub(super) argument_case: GraphqlNameCase,
    pub(super) id_arg_name: &'a str,
    pub(super) key_arg_name: &'a str,
    pub(super) managed_version_field_present: bool,
    pub(super) expected_version_arg_name: &'a str,
}

pub(super) struct PublicMutationAvailability {
    pub(super) generates_public_create: bool,
    pub(super) generates_public_upsert: bool,
    pub(super) generates_public_update: bool,
}

pub(super) fn validate_mutation_shapes_and_policies(
    args: MutationShapesValidationInput<'_>,
) -> syn::Result<PublicMutationAvailability> {
    let MutationShapesValidationInput {
        struct_name,
        entity_meta,
        fields,
        operation_authorizations,
        has_search,
        keyset_parts,
        graphql_create_input_fields,
        graphql_update_input_fields,
        supports_nested_create,
        generates_standard_write_surface,
        composite_graphql_writes,
        mutations_disabled,
        has_notify_handler,
        nested_create,
        nested_input_fields,
        graphql_upsert_enabled,
        argument_case,
        id_arg_name,
        key_arg_name,
        managed_version_field_present,
        expected_version_arg_name,
    } = args;
    if operation_authorizations.contains_key("search") && !has_search {
        return Err(syn::Error::new_spanned(
            struct_name,
            "operation authorization category `search` requires a generated search operation; mark at least one supported field as searchable",
        ));
    }
    if operation_authorizations.contains_key("keyset_list") && keyset_parts.is_none() {
        return Err(syn::Error::new_spanned(
            struct_name,
            "operation authorization category `keyset_list` requires a generated keyset operation; configure graphql_entity keyset = \"field asc|desc, ...\"",
        ));
    }
    // A GraphQL input object must declare at least one field. When every
    // create (or update) column is a generated key, a managed timestamp,
    // `skip_input` or `write = false`, the public input would be empty, so the
    // roots that accept it are not generated. The Rust repository inputs keep
    // every repository-writable column, so repository and transaction writes
    // are unaffected. Input-free roots (delete, delete_many) do not depend on
    // writable fields.
    let public_create_input_available = !graphql_create_input_fields.is_empty();
    let public_update_input_available = !graphql_update_input_fields.is_empty();
    if supports_nested_create
        && (!generates_standard_write_surface
            || mutations_disabled
            || !public_create_input_available
            || entity_meta
                .mutation_shapes
                .as_ref()
                .is_some_and(|shapes| !shapes.iter().any(|shape| shape == "create")))
    {
        return Err(syn::Error::new_spanned(
            struct_name,
            "nested_create requires an available generated create mutation and a writable, single-primary-key entity",
        ));
    }
    if supports_nested_create && has_notify_handler {
        return Err(syn::Error::new_spanned(
            struct_name,
            "nested_create requires transactional mutation hooks and deferred actions instead of notify_with",
        ));
    }
    if !nested_create.keys.is_empty() && nested_input_fields.is_empty() {
        return Err(syn::Error::new_spanned(
            struct_name,
            "nested_create requires at least one public child input field apart from the server bindings",
        ));
    }

    // Composite-key entities generate only the single-row, key-addressed
    // writes: create, update and delete (#1617).
    let generates_key_addressed_writes =
        generates_standard_write_surface || composite_graphql_writes;
    let generates_public_create = (entity_meta.append_only || generates_key_addressed_writes)
        && public_create_input_available;
    let generates_public_upsert =
        generates_standard_write_surface && graphql_upsert_enabled && public_create_input_available;
    let generates_public_update = generates_key_addressed_writes && public_update_input_available;
    let generates_public_update_many =
        generates_standard_write_surface && public_update_input_available;
    let zero_input_reason = |category: &str| -> Option<&'static str> {
        match category {
            "create" | "upsert"
                if (entity_meta.append_only || generates_key_addressed_writes)
                    && !public_create_input_available =>
            {
                Some(
                    "the entity has no publicly writable create field (each create column is a generated key, a managed timestamp, skip_input or write = false), so no CreateInput or create/upsert mutation is generated",
                )
            }
            "update" | "update_many"
                if generates_key_addressed_writes && !public_update_input_available =>
            {
                Some(
                    "the entity has no publicly writable update field (each non-key column is a managed timestamp, skip_input or write = false), so no UpdateInput or update/update_many mutation is generated",
                )
            }
            _ => None,
        }
    };
    let generated_category_required = |category: &str, generated: bool| -> syn::Result<()> {
        if operation_authorizations.contains_key(category) && !generated {
            let message = match zero_input_reason(category) {
                Some(reason) => format!(
                    "operation authorization category `{category}` requires the entity to generate that GraphQL operation, but {reason}"
                ),
                None => format!(
                    "operation authorization category `{category}` requires the entity to generate that GraphQL operation"
                ),
            };
            return Err(syn::Error::new_spanned(struct_name, message));
        }
        Ok(())
    };
    generated_category_required("create", generates_public_create)?;
    generated_category_required("upsert", generates_public_upsert)?;
    generated_category_required("update", generates_public_update)?;
    generated_category_required("update_many", generates_public_update_many)?;
    for category in ["create", "upsert", "update", "update_many"] {
        if entity_meta.ai_mutations.contains_key(category)
            && let Some(reason) = zero_input_reason(category)
        {
            return Err(syn::Error::new_spanned(
                struct_name,
                format!(
                    "AI mutation policy `{category}` names an operation that is not generated: {reason}"
                ),
            ));
        }
    }
    generated_category_required("delete", generates_key_addressed_writes)?;
    generated_category_required(
        "delete_many",
        generates_standard_write_surface && !entity_meta.dependent_deletes,
    )?;
    if entity_meta.dependent_deletes && entity_meta.ai_mutations.contains_key("delete_many") {
        return Err(syn::Error::new_spanned(
            struct_name,
            "dependent_deletes disables delete_many; remove its AI mutation policy",
        ));
    }
    if let Some(shapes) = &entity_meta.mutation_shapes {
        let shape_span = entity_meta
            .mutation_shapes_span
            .unwrap_or_else(|| struct_name.span());
        for shape in shapes {
            if composite_graphql_writes
                && matches!(shape.as_str(), "upsert" | "update_many" | "delete_many")
            {
                return Err(syn::Error::new(
                    shape_span,
                    format!(
                        "mutation_shapes selects unsupported {shape} mutation: composite-key entities generate only create, update and delete, each addressed by the complete key"
                    ),
                ));
            }
            let available = match shape.as_str() {
                "create" => generates_public_create,
                "upsert" => generates_public_upsert,
                "update" => generates_public_update,
                "update_many" => generates_public_update_many,
                "delete" => generates_key_addressed_writes,
                _ => generates_standard_write_surface,
            };
            if !available {
                let reason = if let Some(reason) = zero_input_reason(shape) {
                    reason
                } else if entity_meta.append_only {
                    "append_only entities generate only create"
                } else if shape == "upsert" && generates_standard_write_surface {
                    "configure graphql_entity upsert = \"field, ...\" to generate it"
                } else {
                    "this entity does not generate standard GraphQL mutations"
                };
                return Err(syn::Error::new(
                    shape_span,
                    format!("mutation_shapes selects unavailable {shape} mutation: {reason}"),
                ));
            }
        }
        // A policy for an operation that is not in the schema can never apply,
        // so it is almost certainly a stale declaration.
        for category in operation_authorizations
            .keys()
            .map(String::as_str)
            .chain(entity_meta.ai_mutations.keys().map(String::as_str))
        {
            let is_mutation = matches!(
                category,
                "create" | "upsert" | "update" | "update_many" | "delete" | "delete_many"
            );
            if is_mutation && !shapes.iter().any(|selected| selected == category) {
                return Err(syn::Error::new(
                    shape_span,
                    format!(
                        "`{category}` is declared for operation authorization or AI mutation policy but mutation_shapes does not select it"
                    ),
                ));
            }
        }
    }
    // #908: a principal-bound key and a hook acknowledgement belong to the
    // generated GraphQL upsert. A generated create has no binding and would
    // store the key type's default value.
    // #1171: `transient_input` may target any subset of `create`, `update`,
    // `delete`, and `upsert`, and each selected mutation must be generated.
    {
        let shape_selected = |shape: &str| {
            entity_meta
                .mutation_shapes
                .as_ref()
                .is_none_or(|shapes| shapes.iter().any(|selected| selected == shape))
        };
        let public_upsert =
            !mutations_disabled && generates_public_upsert && shape_selected("upsert");
        for (option, span) in [
            (
                "upsert_bound_key",
                entity_meta.upsert_bound_keys.first().map(|key| key.span),
            ),
            ("upsert_acknowledge", entity_meta.upsert_acknowledge),
        ] {
            let Some(span) = span else {
                continue;
            };
            if !public_upsert {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "{option} requires the generated GraphQL upsert mutation: declare upsert = \"...\" over public or bound key fields, keep mutations enabled and select upsert in mutation_shapes"
                    ),
                ));
            }
        }
        if let Some(receipt) = &entity_meta.create_receipt {
            if entity_meta.create_acknowledge.is_some() {
                return Err(syn::Error::new_spanned(
                    receipt,
                    "create_receipt and create_acknowledge are mutually exclusive",
                ));
            }
            if mutations_disabled
                || !generates_public_create
                || !shape_selected("create")
                || supports_nested_create
                || entity_meta.nested_create_keys.is_some()
            {
                return Err(syn::Error::new_spanned(
                    receipt,
                    "create_receipt requires a standalone generated GraphQL create mutation",
                ));
            }
        }
        // #1618: a create acknowledgement belongs to the generated GraphQL
        // create, standard, composite or append-only. Nested creates write
        // several entities through child pipelines and are not acknowledged.
        if let Some(span) = entity_meta.create_acknowledge {
            if !(!mutations_disabled && generates_public_create && shape_selected("create")) {
                return Err(syn::Error::new(
                    span,
                    "create_acknowledge requires the generated GraphQL create mutation: keep mutations enabled, include a public create field and select create in mutation_shapes",
                ));
            }
            if supports_nested_create || entity_meta.nested_create_keys.is_some() {
                return Err(syn::Error::new(
                    span,
                    "create_acknowledge cannot be combined with nested_create or nested_create_keys: a nested create writes rows of several entities, which one acknowledged key cannot replay",
                ));
            }
        }
        if let Some(transient) = &entity_meta.transient_input {
            if let Some(path) = &transient.prepare_create
                && (!transient.on.create
                    || supports_nested_create
                    || entity_meta.nested_create_keys.is_some())
            {
                return Err(syn::Error::new_spanned(
                    path,
                    "prepare_create requires transient_input on a standalone create",
                ));
            }
            if transient.on.upsert && !public_upsert {
                return Err(syn::Error::new(
                    transient.span,
                    "transient_input requires the generated GraphQL upsert mutation: declare upsert = \"...\" over public or bound key fields, keep mutations enabled and select upsert in mutation_shapes",
                ));
            }
            if transient.on.create {
                if !(!mutations_disabled && generates_public_create && shape_selected("create")) {
                    return Err(syn::Error::new(
                        transient.on_span,
                        "transient_input on `create` requires the generated GraphQL create mutation: keep mutations enabled, include a public create field and select create in mutation_shapes",
                    ));
                }
                if entity_meta.nested_create_keys.is_some() {
                    return Err(syn::Error::new(
                        transient.span,
                        "transient_input on `create` cannot be combined with nested_create_keys: nested child creates do not carry the child's transient input argument",
                    ));
                }
            }
            if transient.on.update
                && !(!mutations_disabled && generates_public_update && shape_selected("update"))
            {
                return Err(syn::Error::new(
                    transient.on_span,
                    "transient_input on `update` requires the generated GraphQL update mutation: keep mutations enabled, include a public update field and select update in mutation_shapes",
                ));
            }
            if transient.on.delete
                && !(!mutations_disabled
                    && generates_key_addressed_writes
                    && shape_selected("delete"))
            {
                return Err(syn::Error::new(
                    transient.on_span,
                    "transient_input on `delete` requires the generated GraphQL delete mutation: keep mutations enabled on a writable entity and select delete in mutation_shapes",
                ));
            }
            let transient_arg_name = apply_graphql_case(&transient.name, argument_case);
            if composite_graphql_writes
                && (transient.on.update || transient.on.delete)
                && transient_arg_name == key_arg_name
            {
                return Err(syn::Error::new(
                    transient.name_span,
                    "transient_input name collides with the generated composite `key` argument",
                ));
            }
            // Composite update and delete take `key`, not `id`.
            if !composite_graphql_writes
                && (transient.on.update || transient.on.delete)
                && transient_arg_name == id_arg_name
            {
                return Err(syn::Error::new(
                    transient.name_span,
                    "transient_input name collides with the generated `id` argument",
                ));
            }
            if (transient.on.update || transient.on.delete)
                && managed_version_field_present
                && transient_arg_name == expected_version_arg_name
            {
                return Err(syn::Error::new(
                    transient.name_span,
                    "transient_input name collides with the generated `expected_version` argument",
                ));
            }
        }
        if let Some(key) = entity_meta.upsert_bound_keys.first()
            && generates_public_create
            && shape_selected("create")
        {
            return Err(syn::Error::new(
                key.span,
                "upsert_bound_key requires mutation_shapes without create: a generated create has no principal binding and would store the key type's default value",
            ));
        }
    }
    // #851: a required ExpectedVersion and a conditional assurance selector
    // govern the single-row update only. Every other root that rewrites an
    // existing row would bypass them, so the entity must not generate one.
    // A declared `set_null` relation lets the database (or a dependent-delete
    // plan) rewrite the row when its parent is deleted, so it is refused too.
    // `cascade` deletes the row instead, and is refused by
    // `delete_expected_version = "required"` (#1171).
    let mut set_null_relation = None;
    let mut cascade_relation = None;
    for field in fields {
        let meta = parse_field_metadata(field)?;
        if !meta.is_relation {
            continue;
        }
        if set_null_relation.is_none() && meta.relation_on_delete.as_deref() == Some("set_null") {
            set_null_relation = field.ident.as_ref().map(ToString::to_string);
        }
        if cascade_relation.is_none() && meta.relation_on_delete.as_deref() == Some("cascade") {
            cascade_relation = field.ident.as_ref().map(ToString::to_string);
        }
    }
    for (option, span) in [
        (
            "update_expected_version = \"required\"",
            entity_meta.update_expected_version_required,
        ),
        (
            "update_assurance",
            entity_meta
                .update_assurance
                .as_ref()
                .map(|selector| selector.span),
        ),
    ] {
        let Some(span) = span else {
            continue;
        };
        let shape_selected = |shape: &str| {
            entity_meta
                .mutation_shapes
                .as_ref()
                .is_none_or(|shapes| shapes.iter().any(|selected| selected == shape))
        };
        let refusal = if mutations_disabled || !generates_public_update {
            Some("requires the generated update mutation".to_owned())
        } else if !shape_selected("update") {
            Some("requires mutation_shapes to select update".to_owned())
        } else if shape_selected("update_many") {
            Some("requires mutation_shapes without update_many: a bulk update writes existing rows without a per-row ExpectedVersion or assurance selection".to_owned())
        } else if generates_public_upsert && shape_selected("upsert") {
            Some("requires mutation_shapes without upsert: an upsert rewrites an existing row without a per-row ExpectedVersion or assurance selection".to_owned())
        } else if entity_meta.dependent_deletes {
            Some("is not supported with dependent_deletes".to_owned())
        } else if let Some(relation) = set_null_relation.as_deref() {
            Some(format!(
                "cannot be combined with relation `{relation}` declaring on_delete = \"set_null\": deleting the related row would rewrite this row without its ExpectedVersion or assurance selection. Use restrict or cascade"
            ))
        } else if option.starts_with("update_expected_version") && !managed_version_field_present {
            Some("requires a #[graphql_orm(version = \"managed\")] field".to_owned())
        } else {
            None
        };
        if let Some(refusal) = refusal {
            return Err(syn::Error::new(span, format!("{option} {refusal}")));
        }
    }
    if let Some(span) = entity_meta.delete_expected_version_required {
        let shape_selected = |shape: &str| {
            entity_meta
                .mutation_shapes
                .as_ref()
                .is_none_or(|shapes| shapes.iter().any(|selected| selected == shape))
        };
        let refusal = if mutations_disabled || !generates_key_addressed_writes {
            Some("requires the generated delete mutation".to_owned())
        } else if !shape_selected("delete") {
            Some("requires mutation_shapes to select delete".to_owned())
        } else if !entity_meta.dependent_deletes && shape_selected("delete_many") {
            Some("requires mutation_shapes without delete_many: a bulk delete removes existing rows without a per-row ExpectedVersion".to_owned())
        } else if let Some(relation) = cascade_relation.as_deref() {
            Some(format!(
                "cannot be combined with relation `{relation}` declaring on_delete = \"cascade\": deleting the related row would delete this row without its ExpectedVersion. Use restrict or set_null"
            ))
        } else if !managed_version_field_present {
            Some("requires a #[graphql_orm(version = \"managed\")] field".to_owned())
        } else {
            None
        };
        if let Some(refusal) = refusal {
            return Err(syn::Error::new(
                span,
                format!("delete_expected_version = \"required\" {refusal}"),
            ));
        }
    }
    Ok(PublicMutationAvailability {
        generates_public_create,
        generates_public_upsert,
        generates_public_update,
    })
}

pub(super) struct TransientInputs {
    pub(super) transient_arg_name: Option<String>,
    pub(super) upsert_has_transient: bool,
    pub(super) upsert_transient_argument: proc_macro2::TokenStream,
    pub(super) upsert_transient_store: proc_macro2::TokenStream,
    pub(super) create_transient_argument: proc_macro2::TokenStream,
    pub(super) create_transient_store: proc_macro2::TokenStream,
    pub(super) create_has_transient: bool,
    pub(super) update_transient_argument: proc_macro2::TokenStream,
    pub(super) update_transient_store: proc_macro2::TokenStream,
    pub(super) update_has_transient: bool,
    pub(super) delete_transient_argument: proc_macro2::TokenStream,
    pub(super) delete_transient_store: proc_macro2::TokenStream,
    pub(super) delete_has_transient: bool,
}

pub(super) fn build_transient_inputs(
    entity_meta: &EntityMetadata,
    argument_case: GraphqlNameCase,
) -> TransientInputs {
    let mut transient_arg_name: Option<String> = None;
    let (transient_argument, transient_store, upsert_store) = match &entity_meta.transient_input {
        Some(transient) => {
            let ty = &transient.ty;
            let (max_bytes, max_nodes) = (transient.max_bytes, transient.max_nodes);
            let bounded = quote! {
                ::graphql_orm::graphql::orm::BoundedTransientInput<#ty, #max_bytes, #max_nodes>
            };
            let name = apply_graphql_case(&transient.name, argument_case);
            let description =
                "Transient input for this request; never stored or published".to_string();
            // `secret` keeps the value out of async-graphql's rendered
            // execution document; the directive marks it in the schema.
            let attribute = quote! {
                #[graphql(
                    name = #name,
                    desc = #description,
                    secret,
                    directive = ::graphql_orm::graphql::orm::transient_input_argument::apply()
                )]
            };
            transient_arg_name = Some(name);
            // The catalogue records the declared type, not the wrapper.
            // Create/update/delete store through `hook_ctx`; the upsert
            // adapter stores through its `__gom_tx` binding.
            if transient.required {
                (
                    quote! { #attribute #[__gom_catalogue_type(#ty)] __gom_transient: #bounded, },
                    quote! { hook_ctx.__set_transient_input::<#ty>(__gom_transient.0)?; },
                    quote! { __gom_tx.__set_transient_input::<#ty>(__gom_transient.0)?; },
                )
            } else {
                (
                    quote! {
                        #attribute
                        #[__gom_catalogue_type(::std::option::Option<#ty>)]
                        __gom_transient: ::std::option::Option<#bounded>,
                    },
                    quote! {
                        if let ::std::option::Option::Some(__gom_transient) = __gom_transient {
                            hook_ctx.__set_transient_input::<#ty>(__gom_transient.0)?;
                        }
                    },
                    quote! {
                        if let ::std::option::Option::Some(__gom_transient) = __gom_transient {
                            __gom_tx.__set_transient_input::<#ty>(__gom_transient.0)?;
                        }
                    },
                )
            }
        }
        None => (quote! {}, quote! {}, quote! {}),
    };
    let transient_for = |enabled: bool| {
        if enabled {
            (transient_argument.clone(), transient_store.clone(), true)
        } else {
            (quote! {}, quote! {}, false)
        }
    };
    // Upsert checks request-variable defaults through the adapter's
    // `__GOM_TRANSIENT_ARGUMENT`, and only when `on` includes `upsert`.
    let upsert_has_transient = entity_meta
        .transient_input
        .as_ref()
        .is_some_and(|t| t.on.upsert);
    let (upsert_transient_argument, upsert_transient_store) = if upsert_has_transient {
        (transient_argument.clone(), upsert_store.clone())
    } else {
        (quote! {}, quote! {})
    };
    let (create_transient_argument, create_transient_store, create_has_transient) = transient_for(
        entity_meta
            .transient_input
            .as_ref()
            .is_some_and(|t| t.on.create),
    );
    let (update_transient_argument, update_transient_store, update_has_transient) = transient_for(
        entity_meta
            .transient_input
            .as_ref()
            .is_some_and(|t| t.on.update),
    );
    let (delete_transient_argument, delete_transient_store, delete_has_transient) = transient_for(
        entity_meta
            .transient_input
            .as_ref()
            .is_some_and(|t| t.on.delete),
    );
    TransientInputs {
        transient_arg_name,
        upsert_has_transient,
        upsert_transient_argument,
        upsert_transient_store,
        create_transient_argument,
        create_transient_store,
        create_has_transient,
        update_transient_argument,
        update_transient_store,
        update_has_transient,
        delete_transient_argument,
        delete_transient_store,
        delete_has_transient,
    }
}
