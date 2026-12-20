use super::primary_key::{PrimaryKeyField, keyset_order_fingerprint};
use super::queries;
use super::sql_binds::push_field_sql_value_tokens;
use crate::backend::BackendKind;
use crate::entity::{
    EntityMetadata, FieldMetadata, RelationConditionValue, decimal_definition_tokens, is_bool_type,
    is_option_type, is_string_type, is_uuid_type, option_inner_type, parse_field_metadata,
    relation_column_identity, type_path_last_ident,
};
use crate::naming::{GraphqlNameCase, apply_graphql_case, graphql_field_name, selected_field_case};
use quote::quote;
use syn::spanned::Spanned;
use syn::{DeriveInput, Field};

pub(super) fn changed_where_field(
    field: &syn::Field,
    meta: &FieldMetadata,
    graphql_name: &str,
) -> syn::Result<(String, String, proc_macro2::TokenStream)> {
    let inner = option_inner_type(&field.ty).unwrap_or(&field.ty);
    let kind = meta.filterable.as_deref();
    let scalar = match kind {
        Some("string") => is_string_type(inner),
        Some("uuid") => is_uuid_type(inner),
        Some("bool" | "boolean") => is_bool_type(inner),
        Some("int64") => type_path_last_ident(inner).is_some_and(|name| name == "i64"),
        Some("number") => type_path_last_ident(inner).is_some_and(|name| {
            ["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64"]
                .iter()
                .any(|kind| name == kind)
        }),
        Some("decimal") => {
            (meta.decimal.is_some() || meta.mssql_money)
                && type_path_last_ident(inner).is_some_and(|name| name == "Decimal")
        }
        _ => false,
    };
    if !scalar
        || !meta.filter_exposure().is_public()
        || !meta.graphql_readable()
        || !meta.subscribe
        || meta.graphql_skip
        || meta.subscription_custom_resolver
        || meta.is_relation
        || meta.skip_db
        || meta.is_json_field
        || meta.spatial.is_some()
    {
        return Err(syn::Error::new_spanned(
            field,
            "#[subscription_filterable] requires a persisted, subscribable scalar with an enabled string, uuid, boolean, integer, or decimal filter",
        ));
    }
    let ident = &field.ident;
    let value = if is_option_type(&field.ty) {
        quote! { row.#ident.as_ref() }
    } else {
        quote! { ::std::option::Option::Some(&row.#ident) }
    };
    let read = quote! { |row: &Self::Row| #value };
    let compile = match kind {
        Some("int64") => quote! { operands.compile_signed64(#read) },
        Some("decimal") => {
            let definition = decimal_definition_tokens(meta);
            quote! { operands.compile_decimal(#read, #definition) }
        }
        _ => quote! { operands.compile(#read) },
    };
    let scalar = match kind {
        Some("string") => "String".to_owned(),
        Some("uuid") => "UUID".to_owned(),
        Some("bool" | "boolean") => "Boolean".to_owned(),
        Some("int64") => "Signed64".to_owned(),
        Some("number") => type_path_last_ident(inner)
            .expect("validated integer type")
            .to_string(),
        Some("decimal") => match meta.decimal {
            _ if meta.mssql_money => "Money".to_owned(),
            Some((precision, scale)) => format!("Decimal:{precision}:{scale}"),
            None => unreachable!("validated decimal definition"),
        },
        _ => unreachable!("validated Changed filter scalar"),
    };
    Ok((
        graphql_name.to_owned(),
        format!("{graphql_name}:{scalar}"),
        quote! {
            ::graphql_orm::graphql::subscriptions::ChangedWhereField {
                name: #graphql_name,
                compile: |operands| #compile,
            }
        },
    ))
}

#[derive(Copy, Clone)]
enum PropagationValueKind {
    String,
    Uuid,
    Int,
    Float,
    Bool,
}

fn classify_propagation_value_type(ty: &syn::Type) -> Option<(PropagationValueKind, bool)> {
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
                    "String" => PropagationValueKind::String,
                    "Uuid" => PropagationValueKind::Uuid,
                    "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64"
                    | "usize" => PropagationValueKind::Int,
                    "f32" | "f64" => PropagationValueKind::Float,
                    "bool" => PropagationValueKind::Bool,
                    _ => return None,
                };
                return Some((kind, is_option));
            }
            _ => return None,
        }
    }
}

fn propagation_condition_value_matches_kind(
    value: &RelationConditionValue,
    kind: PropagationValueKind,
) -> bool {
    matches!(
        (value, kind),
        (
            RelationConditionValue::String(_),
            PropagationValueKind::String
        ) | (
            RelationConditionValue::Integer(_),
            PropagationValueKind::Int
        ) | (
            RelationConditionValue::Float(_),
            PropagationValueKind::Float
        ) | (
            RelationConditionValue::Boolean(_),
            PropagationValueKind::Bool
        )
    )
}

fn propagation_condition_value_tokens(value: &RelationConditionValue) -> proc_macro2::TokenStream {
    match value {
        RelationConditionValue::String(value) => {
            quote! { ::graphql_orm::graphql::subscriptions::PropagationConditionValue::String(#value) }
        }
        RelationConditionValue::Integer(value) => {
            quote! { ::graphql_orm::graphql::subscriptions::PropagationConditionValue::Int(#value) }
        }
        RelationConditionValue::Float(value) => {
            quote! { ::graphql_orm::graphql::subscriptions::PropagationConditionValue::Float(#value) }
        }
        RelationConditionValue::Boolean(value) => {
            quote! { ::graphql_orm::graphql::subscriptions::PropagationConditionValue::Bool(#value) }
        }
    }
}

struct PropagatedSourceCondition {
    field_ident: syn::Ident,
    member: String,
    value: RelationConditionValue,
}

struct PropagatedTargetCondition {
    raw_member: String,
    normalized_member: String,
    value: RelationConditionValue,
}

pub(super) struct PropagatedRelation {
    hidden: Vec<bool>,
    rust_name: String,
    policy: Option<String>,
    graphql_name: String,
    report_as_updated: bool,
    source_fields: Vec<(syn::Ident, syn::Type, FieldMetadata)>,
    target_fields: Vec<String>,
    target_type: syn::Ident,
    source_condition: Option<PropagatedSourceCondition>,
    target_condition: Option<PropagatedTargetCondition>,
}

pub(super) fn collect_propagated_relations(
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    pk_field: &syn::Ident,
    backend: BackendKind,
    is_repository_entity: bool,
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
) -> syn::Result<Vec<PropagatedRelation>> {
    let mut propagated_relations: Vec<PropagatedRelation> = Vec::new();
    for field in fields {
        let meta = parse_field_metadata(field)?;
        if !meta.is_relation || meta.relation_propagate_change.as_deref() != Some("up") {
            continue;
        }

        let field_name = field.ident.clone().ok_or_else(|| {
            syn::Error::new_spanned(field, "GraphQLOperations requires named fields")
        })?;
        let rust_name = field_name.to_string();
        let graphql_name =
            graphql_field_name(&meta, &rust_name, graphql_rename_fields, serde_rename_all);
        let source_names = meta.relation_from_fields.clone().unwrap_or_else(|| {
            vec![
                meta.relation_from
                    .clone()
                    .unwrap_or_else(|| pk_field.to_string()),
            ]
        });
        let target_fields = meta
            .relation_to_fields
            .clone()
            .unwrap_or_else(|| vec![meta.relation_to.clone().unwrap_or_else(|| "id".to_string())]);
        if source_names.is_empty() || source_names.len() != target_fields.len() {
            return Err(syn::Error::new_spanned(
                field,
                "propagate_change requires equal nonempty from/to tuples",
            ));
        }
        let mut source_fields = Vec::new();
        for source in source_names {
            let candidate = fields.iter().find(|candidate| candidate.ident.as_ref().is_some_and(|ident| ident == source.as_str()))
                .ok_or_else(|| syn::Error::new_spanned(field, format!("Relation '{rust_name}' references unknown propagation source field '{source}'")))?;
            let metadata = parse_field_metadata(candidate)?;
            if metadata.is_relation
                || metadata.skip_db
                || classify_propagation_value_type(&candidate.ty).is_none()
            {
                return Err(syn::Error::new_spanned(
                    candidate,
                    "propagate_change source fields must be persisted scalar fields",
                ));
            }
            source_fields.push((
                // The lookup searches only the validated named entity fields.
                candidate.ident.clone().expect("named field"),
                candidate.ty.clone(),
                metadata,
            ));
        }
        let source_condition = if let Some(condition) = &meta.relation_source_condition {
            let candidate = fields
                .iter()
                .find(|candidate| {
                    candidate
                        .ident
                        .as_ref()
                        .is_some_and(|ident| ident == condition.member.as_str())
                })
                .ok_or_else(|| {
                    syn::Error::new_spanned(
                        field,
                        format!(
                            "Relation '{rust_name}' source_condition references unknown field '{}'",
                            condition.member
                        ),
                    )
                })?;
            let cond_meta = parse_field_metadata(candidate)?;
            if cond_meta.is_relation
                || cond_meta.skip_db
                || cond_meta.enum_text
                || cond_meta.is_json_field
                || cond_meta.spatial.is_some()
            {
                return Err(syn::Error::new_spanned(
                    candidate,
                    "propagate_change source_condition requires a persisted scalar field",
                ));
            }
            let (kind, _) = classify_propagation_value_type(&candidate.ty).ok_or_else(|| {
                syn::Error::new_spanned(
                    &candidate.ty,
                    "propagate_change source_condition fields must be String/int/float/bool (optionals allowed)",
                )
            })?;
            if !propagation_condition_value_matches_kind(&condition.value, kind) {
                return Err(syn::Error::new_spanned(
                    field,
                    "propagate_change source_condition value does not match the source field type",
                ));
            }
            if !is_repository_entity
                && (!cond_meta.graphql_readable()
                    || cond_meta.graphql_skip
                    || !cond_meta.subscribe
                    || cond_meta.subscription_custom_resolver)
            {
                return Err(syn::Error::new_spanned(
                    field,
                    format!(
                        "propagate_change source_condition field `{}` must be statically GraphQL-readable and subscribable; remove private/input_only, #[graphql(skip)] and #[graphql(skip_output)] and keep read = true and subscribe = true. Use #[graphql_orm(skip_input)] for input exclusion only",
                        condition.member
                    ),
                ));
            }
            Some(PropagatedSourceCondition {
                field_ident: candidate.ident.clone().expect("named field"),
                member: condition.member.clone(),
                value: condition.value.clone(),
            })
        } else {
            None
        };
        let target_condition =
            meta.relation_target_condition
                .as_ref()
                .map(|condition| PropagatedTargetCondition {
                    raw_member: condition.member.clone(),
                    normalized_member: relation_column_identity(backend, &condition.member, true),
                    value: condition.value.clone(),
                });
        let target_type = crate::entity::relation_target_ident(
            meta.relation_target.as_deref().unwrap_or("Unknown"),
            meta.relation_target_span.unwrap_or_else(|| field.span()),
        )?;
        let mut hidden = Vec::new();
        let mut target_fields = target_fields;
        if !meta.relation_hidden_source_keys.is_empty() {
            if is_repository_entity {
                return Err(syn::Error::new_spanned(
                    field,
                    "hidden_source_key requires a GraphQL source",
                ));
            }
            for ((name, _, _), target) in source_fields.iter().zip(&mut target_fields) {
                hidden.push(
                    meta.relation_hidden_source_keys
                        .iter()
                        .any(|pair| name == &pair.from && pair.to == *target),
                );
                *target = relation_column_identity(backend, target, true);
            }
        }
        propagated_relations.push(PropagatedRelation {
            hidden,
            rust_name,
            policy: meta.read_policy.clone(),
            graphql_name,
            report_as_updated: meta.relation_propagate_as_updated,
            source_fields,
            target_fields,
            target_type,
            source_condition,
            target_condition,
        });
    }
    Ok(propagated_relations)
}

pub(super) struct SubscriptionPropagationInput<'a> {
    pub(super) input: &'a DeriveInput,
    pub(super) fields: &'a syn::punctuated::Punctuated<Field, syn::token::Comma>,
    pub(super) entity_meta: &'a EntityMetadata,
    pub(super) backend: BackendKind,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) resolver_auth_mode: &'a proc_macro2::TokenStream,
    pub(super) rls_request_guard: &'a proc_macro2::TokenStream,
    pub(super) primary_key_fields: &'a [PrimaryKeyField],
    pub(super) has_composite_primary_key: bool,
    pub(super) pk_field: &'a syn::Ident,
    pub(super) pk_type: &'a proc_macro2::TokenStream,
    pub(super) key_type: &'a syn::Ident,
    pub(super) changed_event: &'a syn::Ident,
    pub(super) subscription_name: &'a str,
    pub(super) subscription_scope_enforcement: &'a proc_macro2::TokenStream,
    pub(super) changed_replay: bool,
    pub(super) keyset_parts: Option<&'a [queries::KeysetPart]>,
    pub(super) propagated_relations: &'a [PropagatedRelation],
}

pub(super) struct SubscriptionPropagationEmission {
    pub(super) subscription_key_visibility: proc_macro2::TokenStream,
    pub(super) subscription_key_method: proc_macro2::TokenStream,
    pub(super) subscription_identity_type: proc_macro2::TokenStream,
    pub(super) subscription_extra_key_field: proc_macro2::TokenStream,
    pub(super) subscription_key_initializer: proc_macro2::TokenStream,
    pub(super) propagated_event_id: proc_macro2::TokenStream,
    pub(super) propagation_entity_key: proc_macro2::TokenStream,
    pub(super) propagated_subscription_emitter: proc_macro2::TokenStream,
    pub(super) propagation_blocks: Vec<proc_macro2::TokenStream>,
}

pub(super) fn emit_subscription_propagation_helpers(
    args: SubscriptionPropagationInput<'_>,
) -> syn::Result<SubscriptionPropagationEmission> {
    let SubscriptionPropagationInput {
        input,
        fields,
        entity_meta,
        backend,
        struct_name,
        backend_marker,
        resolver_auth_mode,
        rls_request_guard,
        primary_key_fields,
        has_composite_primary_key,
        pk_field,
        pk_type,
        key_type,
        changed_event,
        subscription_name,
        subscription_scope_enforcement,
        changed_replay,
        keyset_parts,
        propagated_relations,
    } = args;
    let subscription_key_binds = primary_key_fields
        .iter()
        .map(|field| {
            let name = &field.field_name;
            push_field_sql_value_tokens(
                backend,
                struct_name,
                quote! { entity.#name.clone() },
                &field.field_type,
                &field.meta,
                quote! { ::graphql_orm::sqlx::Error },
            )
        })
        .collect::<Vec<_>>();
    let subscription_key_visibility =
        if crate::entity::has_repository_entity_attribute(&input.attrs) {
            quote! {}
        } else {
            quote! { pub }
        };
    // Compile-time inputs to the schema's interpretation fingerprint (#671):
    // whether the entity serves `NodeId` (encoded from the entity name and key
    // values) and the exact keyset order fingerprint its cursors are bound to.
    // The runtime adds the entity name, the effective default sort and the
    // key fields. Hashed, never served as text.
    let interpretation_source = format!(
        "node_id={};keyset={}",
        entity_meta.node_id.is_some(),
        keyset_parts
            .map(keyset_order_fingerprint)
            .unwrap_or_default(),
    );
    let changed_started_signal = entity_meta.changed_started;
    let private_source = propagated_relations.iter().any(|r| !r.hidden.is_empty());
    let size_method = if private_source {
        let mut costs = Vec::new();
        for field in fields {
            let meta = parse_field_metadata(field)?;
            let name = &field.ident;
            // Hydrated relation slots must be empty. Never retain an object graph.
            costs.push(if meta.is_relation && is_option_type(&field.ty) {
                quote! { if row.#name.is_some() { return ::std::primitive::usize::MAX; } }
            } else if meta.is_relation && meta.relation_multiple {
                quote! { if row.#name.capacity() != 0 { return ::std::primitive::usize::MAX; } }
            } else {
                quote! { bytes = bytes.saturating_add(::graphql_orm::graphql::subscriptions::ChangedReplaySize::replay_heap_bytes(&row.#name)); }
            });
        }
        quote! { fn __gom_private_heap(row: &Self) -> ::std::primitive::usize { let mut bytes = 0usize; #(#costs)* bytes } }
    } else {
        quote! {}
    };
    let replay_publisher = if changed_replay {
        let row_fields = fields
            .iter()
            .filter(|_| !private_source)
            .map(|field| &field.ident);
        let key_heap = if has_composite_primary_key {
            let parts = primary_key_fields.iter().map(|field| &field.field_name);
            quote! { #( .saturating_add(ChangedReplaySize::replay_heap_bytes(&payload.key.#parts)) )* }
        } else {
            quote! {}
        };
        quote! {
            #[doc(hidden)]
            fn __gom_publish_changed_replay(
                db: &::graphql_orm::db::Database<#backend_marker>,
                event: ::graphql_orm::graphql::subscriptions::SubscriptionEvent<#changed_event, #backend_marker>,
            ) {
                use ::graphql_orm::graphql::subscriptions::ChangedReplaySize;
                let payload = event.event.as_ref();
                let row_bytes = payload.entity.as_ref().map_or(0usize, |row| {
                    0usize #( .saturating_add(ChangedReplaySize::replay_heap_bytes(&row.#row_fields)) )*
                });
                let event_bytes = ChangedReplaySize::replay_heap_bytes(&payload.id)
                    .saturating_add(ChangedReplaySize::replay_heap_bytes(&payload.source_entity))
                    .saturating_add(ChangedReplaySize::replay_heap_bytes(&payload.source_id))
                    .saturating_add(ChangedReplaySize::replay_heap_bytes(&payload.path))
                    .saturating_add(row_bytes)
                    #key_heap;
                ::graphql_orm::graphql::subscriptions::publish_changed_replay(db, event, event_bytes);
            }
        }
    } else {
        quote! {}
    };
    let subscription_key_method = quote! {
        const __GOM_PRIVATE_SOURCE: bool = #private_source;
        #size_method
        #[doc(hidden)]
        pub const __GOM_CHANGED_ROOT_NAME: &'static str = #subscription_name;

        #[doc(hidden)]
        pub const __GOM_CHANGED_STARTED_SIGNAL: bool = #changed_started_signal;

        #[doc(hidden)]
        pub const __GOM_CHANGED_REPLAY: bool = #changed_replay;

        #replay_publisher

        #[doc(hidden)]
        pub const __GOM_INTERPRETATION_SOURCE: &'static str = #interpretation_source;

        #[doc(hidden)]
        #subscription_key_visibility fn __gom_authorize_changed_operation(ctx: &::graphql_orm::async_graphql::Context<'_>)
            -> ::graphql_orm::async_graphql::Result<()> {
            let _auth_subject = ::graphql_orm::graphql::auth::enforce_resolver_auth(ctx, #resolver_auth_mode)?; #rls_request_guard
            #subscription_scope_enforcement
            ::graphql_orm::graphql::assurance::enforce_operation_assurance(
                ctx, ::graphql_orm::graphql::orm::GraphqlOperationKind::Subscription, #subscription_name,
            )
        }
        #[doc(hidden)]
        #subscription_key_visibility fn __gom_subscription_key_values(entity: &Self) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
            let mut bind_values = ::std::vec::Vec::new();
            #(#subscription_key_binds)*
            bind_values
        }
    };
    let subscription_identity_type = if has_composite_primary_key {
        quote! { ::std::string::String }
    } else {
        quote! { #pk_type }
    };
    let subscription_extra_key_field = if has_composite_primary_key {
        quote! { pub key: #key_type, }
    } else {
        quote! {}
    };
    let subscription_key_initializer = if has_composite_primary_key {
        quote! { key: id.clone(), }
    } else {
        quote! {}
    };
    let propagated_event_id = if has_composite_primary_key {
        quote! { ::graphql_orm::graphql::orm::composite_key_id(&Self::__gom_key_values(&id)) }
    } else {
        quote! { id.clone() }
    };
    let propagation_entity_key = if has_composite_primary_key {
        let components = primary_key_fields.iter().map(|field| {
            let name = &field.field_name;
            quote! { #name: entity.#name.clone() }
        });
        quote! { #key_type { #(#components),* } }
    } else {
        quote! { entity.#pk_field.clone() }
    };
    let queue_witness = if changed_replay {
        quote! { hook_ctx.queue_changed_replay(witness, Self::__gom_publish_changed_replay); }
    } else {
        quote! {
            if companion_origin || commit_only {
                hook_ctx.queue_companion_witness(witness);
            } else {
                hook_ctx.queue_event(witness);
            }
        }
    };
    let propagated_witness_emission = if crate::entity::has_repository_entity_attribute(
        &input.attrs,
    ) {
        quote! {}
    } else {
        quote! {
            if let ::std::option::Option::Some(parent_entity) = parent_entity {
                let mut event = event;
                event.entity = ::std::option::Option::None;
                if let ::std::option::Option::Some(witness) = ::graphql_orm::graphql::subscriptions::SubscriptionEvent::<#changed_event, #backend_marker>::new(
                    event, Self::__gom_subscription_key_values(parent_entity), false, provenance,
                ) { #queue_witness }
            }
        }
    };
    // These are generated host-to-host hooks, like SubscriptionEvent::new.
    // Public entity expansions may cross Rust crates. Keep repository-only
    // entity hooks private; visibility grants no subscriber release authority.
    let is_companion_projection = entity_meta.changed_source_companion.is_some();
    let propagated_observer_emission = if is_companion_projection {
        quote! {}
    } else {
        quote! {
            if !companion_origin {
                if commit_only {
                    hook_ctx.queue_changed_replay(event.clone(), ::graphql_orm::db::Database::emit_event);
                } else { hook_ctx.queue_event(event.clone()); }
            }
        }
    };
    let propagated_event_entity = if is_companion_projection || private_source {
        quote! { ::std::option::Option::None }
    } else {
        quote! { if companion_origin { None } else { parent_entity.cloned() } }
    };
    let propagated_subscription_emitter = quote! {
        #[doc(hidden)]
        #subscription_key_visibility fn __gom_propagation_key(entity: &Self) -> #key_type {
            #propagation_entity_key
        }

        #[doc(hidden)]
        #[allow(clippy::too_many_arguments, unused_variables)]
        #subscription_key_visibility fn __gom_queue_propagated_changed_event(
            hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
            action: ::graphql_orm::graphql::orm::ChangeAction,
            source_action: ::graphql_orm::graphql::orm::ChangeAction,
            id: #key_type,
            parent_entity: ::std::option::Option<&Self>,
            source_entity: &str,
            source_id: &str,
            path: ::std::vec::Vec<::std::string::String>,
            provenance: ::std::vec::Vec<::graphql_orm::graphql::subscriptions::SubscriptionEventSource<#backend_marker>>,
            companion_origin: bool,
        ) {
            let event = #changed_event {
                action,
                change_kind: ::graphql_orm::graphql::orm::ChangeKind::Propagated,
                id: #propagated_event_id,
                #subscription_key_initializer
                source_entity: (source_action != ::graphql_orm::graphql::orm::ChangeAction::Deleted).then(|| source_entity.to_string()),
                source_id: (source_action != ::graphql_orm::graphql::orm::ChangeAction::Deleted).then(|| source_id.to_string()),
                path,
                entity: #propagated_event_entity,
            };
            let commit_only = Self::__GOM_PRIVATE_SOURCE || provenance.iter().any(|source| source.requires_commit());
            #propagated_observer_emission
            #propagated_witness_emission
        }
    };
    let is_repository_entity = crate::entity::has_repository_entity_attribute(&input.attrs);
    let case_sensitive = backend == BackendKind::Postgres;
    let propagation_blocks: Vec<proc_macro2::TokenStream> = propagated_relations.iter()
        .map(|relation| -> syn::Result<proc_macro2::TokenStream> {
            let relation_name = &relation.graphql_name;
            let target_type = &relation.target_type;
            let target_const_type = if target_type == "Self" {
                struct_name
            } else {
                target_type
            };
            let target_fields = &relation.target_fields;
            // This edge controls the emitted action. The original action still
            // controls delete provenance and traversal through subsequent edges.
            let parent_action = if relation.report_as_updated {
                quote! { ::graphql_orm::graphql::orm::ChangeAction::Updated }
            } else {
                quote! { action }
            };
            let mut value_tokens = Vec::new();
            let mut optional_checks = Vec::new();
            let mut source_names = Vec::new();
            for (field, ty, metadata) in &relation.source_fields {
                source_names.push(field.to_string());
                if is_option_type(ty) { optional_checks.push(quote! { entity.#field.is_some() }); }
                value_tokens.push(push_field_sql_value_tokens(backend, struct_name,
                    quote! { entity.#field.clone() }, ty, metadata, quote! { ::graphql_orm::sqlx::Error }));
            }
            let (source_condition_descriptor, source_condition_value) = match &relation.source_condition {
                Some(condition) => {
                    let member = &condition.member;
                    let field_ident = &condition.field_ident;
                    let value = propagation_condition_value_tokens(&condition.value);
                    (
                        quote! {
                            ::std::option::Option::Some(
                                ::graphql_orm::graphql::subscriptions::PropagationCondition {
                                    member: #member,
                                    value: #value,
                                }
                            )
                        },
                        quote! {
                            ::graphql_orm::graphql::subscriptions::ToPropagationSqlValue::to_propagation_sql_value(&entity.#field_ident)
                        },
                    )
                }
                None => (
                    quote! { ::std::option::Option::None },
                    quote! { ::std::option::Option::None },
                ),
            };
            let (target_condition_descriptor, target_condition_check) = match &relation.target_condition {
                Some(condition) => {
                    let member = &condition.normalized_member;
                    let raw_member = &condition.raw_member;
                    let value = propagation_condition_value_tokens(&condition.value);
                    let compile_check = if is_repository_entity {
                        quote! {}
                    } else {
                        let message = format!(
                            "propagate_change relation `{struct_name}.{relation_name}` uses unreadable or unknown target_condition column `{target_type}.{raw_member}`; target_condition columns must be declared and GraphQL-readable"
                        );
                        quote! {
                            const _: () = assert!(
                                ::graphql_orm::graphql::orm::generated_relation_column_is_readable(
                                    <#target_const_type as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::COLUMNS,
                                    #member,
                                    #case_sensitive,
                                ),
                                concat!(#message),
                            );
                        }
                    };
                    (
                        quote! {
                            ::std::option::Option::Some(
                                ::graphql_orm::graphql::subscriptions::PropagationCondition {
                                    member: #member,
                                    value: #value,
                                }
                            )
                        },
                        compile_check,
                    )
                }
                None => (quote! { ::std::option::Option::None }, quote! {}),
            };
            let bind_values_expr = if optional_checks.is_empty() {
                quote! {{
                    let mut bind_values = ::std::vec::Vec::new();
                    #(#value_tokens)*
                    ::std::option::Option::Some(bind_values)
                }}
            } else {
                quote! {
                    if true #(&& #optional_checks)* {
                        let mut bind_values = ::std::vec::Vec::new();
                        #(#value_tokens)*
                        ::std::option::Option::Some(bind_values)
                    } else {
                        ::std::option::Option::None
                    }
                }
            };
            let hidden = if relation.hidden.is_empty() {
                quote! { ::std::option::Option::None }
            } else {
                let marked = &relation.hidden;
                let rust_name = &relation.rust_name;
                let policy = relation.policy.as_ref().map_or_else(
                    || quote! { ::std::option::Option::None },
                    |v| quote! { ::std::option::Option::Some(#v) },
                );
                quote! {
                    ::std::option::Option::Some(::graphql_orm::graphql::subscriptions::HiddenSource::<Self> {
                        marked: &[#(#marked),*],
                        relation_rust_name: #rust_name,
                        relation_policy: #policy,
                        tuple: |entity| ::std::result::Result::Ok(#bind_values_expr),
                        condition: |entity| { let _ = entity; #source_condition_value },
                        heap_bytes: Self::__gom_private_heap,
                    })
                }
            };
            let hop = quote! {
                {
                    #target_condition_check
                    let __gom_edge = ::graphql_orm::graphql::subscriptions::PropagationEdge {
                        relation: #relation_name,
                        parent_action: #parent_action,
                        fields: &[#((#source_names, #target_fields)),*],
                        source_condition: #source_condition_descriptor,
                        target_condition: #target_condition_descriptor,
                        source_authority: Self::__gom_authorize_changed_operation,
                        target_authority: <#target_type>::__gom_authorize_changed_operation,
                    };
                    let __gom_bind_values = #bind_values_expr;
                    ::graphql_orm::graphql::subscriptions::propagate_relation_hop::<Self, #target_type, _, #backend_marker>(
                        hook_ctx,
                        action,
                        entity,
                        source_entity,
                        source_id,
                        &path,
                        visited,
                        provenance,
                        &__gom_edge,
                        #source_condition_value,
                        __gom_bind_values,
                        #hidden,
                        ::graphql_orm::graphql::subscriptions::PropagationHooks {
                            source_keys: Self::__gom_subscription_key_values,
                            target_keys: <#target_type>::__gom_subscription_key_values,
                            target_key: <#target_type>::__gom_propagation_key,
                            companion_origin,
                            queue_target: <#target_type>::__gom_queue_propagated_changed_event,
                            propagate_target: <#target_type>::__gom_propagate_changed_event,
                        },
                        request,
                    ).await?;
                }
            };
            if relation.hidden.is_empty() {
                Ok(hop)
            } else {
                // Only the originating delete consumes the private image.
                // Later hops still prove their live source.
                Ok(quote! {
                    {
                        let source = if action == ::graphql_orm::graphql::orm::ChangeAction::Deleted && provenance.is_empty() {
                            deleted_image
                        } else {
                            ::std::option::Option::Some(entity)
                        };
                        if let ::std::option::Option::Some(entity) = source {
                            #hop
                        }
                    }
                })
            }
        }).collect::<syn::Result<Vec<_>>>()?;
    // Committed relation transitions (#255): an update that moves a source row
    // away from a target also invalidates that former target, after commit and
    // only under the default-deny historical-edge decision. Writes record each
    // relation's tuples on the transaction before their `After` hooks run;
    // queueing resolves the transaction's net transition (its origin against
    // the latest recorded tuple) and supersedes the one queued before, so an
    // intermediate tuple is never released. The runtime issues the transition
    // and its commit receipt; this code only resolves typed tuples and targets
    // on the transaction.
    let relation_tuple_closure = |relation: &PropagatedRelation| {
        let mut value_tokens = Vec::new();
        let mut optional_checks = Vec::new();
        for (field, ty, metadata) in &relation.source_fields {
            if is_option_type(ty) {
                optional_checks.push(quote! { tuple_row.#field.is_some() });
            }
            value_tokens.push(push_field_sql_value_tokens(
                backend,
                struct_name,
                quote! { tuple_row.#field.clone() },
                ty,
                metadata,
                quote! { ::graphql_orm::sqlx::Error },
            ));
        }
        let source_condition_check = match &relation.source_condition {
            Some(condition) => {
                let field_ident = &condition.field_ident;
                let value = propagation_condition_value_tokens(&condition.value);
                quote! {
                    && ::graphql_orm::graphql::subscriptions::ToPropagationSqlValue::to_propagation_sql_value(&tuple_row.#field_ident)
                        .as_ref()
                        .is_some_and(|actual| (#value).matches_sql_value(actual))
                }
            }
            None => quote! {},
        };
        quote! {
            let relation_tuple = |tuple_row: &Self| -> ::graphql_orm::Result<::std::option::Option<::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>>> {
                if true #(&& #optional_checks)* #source_condition_check {
                    let mut bind_values = ::std::vec::Vec::new();
                    #(#value_tokens)*
                    ::std::result::Result::Ok(::std::option::Option::Some(bind_values))
                } else {
                    ::std::result::Result::Ok(::std::option::Option::None)
                }
            };
        }
    };
    let record_blocks = propagated_relations
        .iter()
        .filter(|relation| relation.hidden.is_empty())
        .map(|relation| {
            let relation_name = &relation.graphql_name;
            let relation_tuple = relation_tuple_closure(relation);
            quote! {
                {
                    #relation_tuple
                    let before_tuple = match before {
                        ::std::option::Option::Some(row) => relation_tuple(row)?,
                        ::std::option::Option::None => ::std::option::Option::None,
                    };
                    let after_tuple = match after {
                        ::std::option::Option::Some(row) => ::std::option::Option::Some(relation_tuple(row)?),
                        ::std::option::Option::None => ::std::option::Option::None,
                    };
                    hook_ctx.__record_relation_write(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        <Self as ::graphql_orm::graphql::orm::Entity>::entity_name(),
                        &source_keys,
                        #relation_name,
                        before_tuple,
                        after_tuple,
                    );
                }
            }
        })
        .collect::<Vec<_>>();
    let transition_blocks = propagated_relations
        .iter()
        .filter(|relation| relation.hidden.is_empty())
        .map(|relation| {
            let relation_name = &relation.graphql_name;
            let target_type = &relation.target_type;
            let target_fields = &relation.target_fields;
            let parent_action = if relation.report_as_updated {
                quote! { ::graphql_orm::graphql::orm::ChangeAction::Updated }
            } else {
                quote! { action }
            };
            let source_names = relation
                .source_fields
                .iter()
                .map(|(field, _, _)| field.to_string())
                .collect::<Vec<_>>();
            let source_condition_descriptor = match &relation.source_condition {
                Some(condition) => {
                    let member = &condition.member;
                    let value = propagation_condition_value_tokens(&condition.value);
                    quote! {
                        ::std::option::Option::Some(
                            ::graphql_orm::graphql::subscriptions::PropagationCondition {
                                member: #member,
                                value: #value,
                            }
                        )
                    }
                }
                None => quote! { ::std::option::Option::None },
            };
            let target_condition_descriptor = match &relation.target_condition {
                Some(condition) => {
                    let member = &condition.normalized_member;
                    let value = propagation_condition_value_tokens(&condition.value);
                    quote! {
                        ::std::option::Option::Some(
                            ::graphql_orm::graphql::subscriptions::PropagationCondition {
                                member: #member,
                                value: #value,
                            }
                        )
                    }
                }
                None => quote! { ::std::option::Option::None },
            };
            let relation_tuple = relation_tuple_closure(relation);
            quote! {
                {
                    #relation_tuple
                    let before_tuple = match before {
                        ::std::option::Option::Some(row) => relation_tuple(row)?,
                        ::std::option::Option::None => ::std::option::Option::None,
                    };
                    let after_tuple = relation_tuple(entity)?;
                    let __gom_edge = ::graphql_orm::graphql::subscriptions::PropagationEdge {
                        relation: #relation_name,
                        parent_action: #parent_action,
                        fields: &[#((#source_names, #target_fields)),*],
                        source_condition: #source_condition_descriptor,
                        target_condition: #target_condition_descriptor,
                        source_authority: Self::__gom_authorize_changed_operation,
                        target_authority: <#target_type>::__gom_authorize_changed_operation,
                    };
                    ::graphql_orm::graphql::subscriptions::propagate_relation_transition_hop::<Self, #target_type, _, #backend_marker>(
                        hook_ctx,
                        action,
                        &source_keys,
                        before_tuple,
                        after_tuple,
                        source_entity,
                        source_id,
                        visited,
                        &__gom_edge,
                        ::graphql_orm::graphql::subscriptions::PropagationHooks {
                            source_keys: Self::__gom_subscription_key_values,
                            target_keys: <#target_type>::__gom_subscription_key_values,
                            target_key: <#target_type>::__gom_propagation_key,
                            companion_origin,
                            queue_target: <#target_type>::__gom_queue_propagated_changed_event,
                            propagate_target: <#target_type>::__gom_propagate_changed_event,
                        },
                        request,
                    )
                    .await?;
                }
            }
        })
        .collect::<Vec<_>>();
    let propagated_subscription_emitter = if propagated_relations.is_empty() {
        propagated_subscription_emitter
    } else {
        quote! {
            #propagated_subscription_emitter

            /// Record a generated write of this row for committed relation
            /// transitions, before its `After` hooks run.
            #[doc(hidden)]
            #subscription_key_visibility fn __gom_record_relation_write(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                before: ::std::option::Option<&Self>,
                after: ::std::option::Option<&Self>,
            ) -> ::graphql_orm::Result<()> {
                let ::std::option::Option::Some(keyed) = after.or(before) else {
                    return ::std::result::Result::Ok(());
                };
                let source_keys = Self::__gom_subscription_key_values(keyed);
                match action {
                    ::graphql_orm::graphql::orm::ChangeAction::Created => hook_ctx.__note_relation_source_created(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        <Self as ::graphql_orm::graphql::orm::Entity>::entity_name(),
                        &source_keys,
                    ),
                    ::graphql_orm::graphql::orm::ChangeAction::Deleted => hook_ctx.__note_relation_source_deleted(
                        ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                        <Self as ::graphql_orm::graphql::orm::Entity>::entity_name(),
                        &source_keys,
                    ),
                    _ => { #(#record_blocks)* }
                }
                ::std::result::Result::Ok(())
            }

            #[doc(hidden)]
            #[allow(clippy::too_many_arguments)]
            #subscription_key_visibility fn __gom_propagate_relation_transitions<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                before: ::std::option::Option<&'a Self>,
                entity: &'a Self,
                source_entity: &'a str,
                source_id: &'a str,
                visited: &'a mut ::std::collections::HashSet<::std::string::String>,
                companion_origin: bool,
                request: ::std::option::Option<&'a ::graphql_orm::async_graphql::Context<'a>>,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                ::std::boxed::Box::pin(async move {
                    // Writes record their tuples before `After` hooks run; this
                    // repeats the record for a write path that did not.
                    if action != ::graphql_orm::graphql::orm::ChangeAction::Updated {
                        return Self::__gom_record_relation_write(hook_ctx, action, before, ::std::option::Option::Some(entity));
                    }
                    let source_keys = Self::__gom_subscription_key_values(entity);
                    let _ = (&source_keys, source_entity, source_id, &visited, companion_origin, request);
                    #(#transition_blocks)*
                    ::std::result::Result::Ok(())
                })
            }
        }
    };
    Ok(SubscriptionPropagationEmission {
        subscription_key_visibility,
        subscription_key_method,
        subscription_identity_type,
        subscription_extra_key_field,
        subscription_key_initializer,
        propagated_event_id,
        propagation_entity_key,
        propagated_subscription_emitter,
        propagation_blocks,
    })
}

pub(super) struct ChangedFrameInput<'a> {
    pub(super) entity_meta: &'a EntityMetadata,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) changed_event: &'a syn::Ident,
    pub(super) changed_event_str: &'a str,
    pub(super) changed_replay: bool,
    pub(super) argument_case: GraphqlNameCase,
    pub(super) field_case_rule: &'a str,
    pub(super) subscription_name: &'a str,
    pub(super) has_composite_primary_key: bool,
    pub(super) key_type: &'a syn::Ident,
    pub(super) subscription_identity_type: &'a proc_macro2::TokenStream,
    pub(super) change_kind_field_name: &'a str,
    pub(super) source_entity_field_name: &'a str,
    pub(super) source_id_field_name: &'a str,
    pub(super) entity_result_field_name: &'a str,
}

pub(super) struct ChangedFrameEmission {
    pub(super) changed_started: bool,
    pub(super) changed_frame: syn::Ident,
    pub(super) changed_payload_type: proc_macro2::TokenStream,
    pub(super) subscription_started_arg: proc_macro2::TokenStream,
    pub(super) subscription_after_arg: proc_macro2::TokenStream,
    pub(super) open_changed: proc_macro2::TokenStream,
    pub(super) after_arg: proc_macro2::TokenStream,
    pub(super) replay_adapter: proc_macro2::TokenStream,
    pub(super) changed_payload_value: proc_macro2::TokenStream,
    pub(super) changed_frame_object: proc_macro2::TokenStream,
}

pub(super) fn emit_changed_frame_and_replay(args: ChangedFrameInput<'_>) -> ChangedFrameEmission {
    let ChangedFrameInput {
        entity_meta,
        struct_name,
        changed_event,
        changed_event_str,
        changed_replay,
        argument_case,
        field_case_rule,
        subscription_name,
        has_composite_primary_key,
        key_type,
        subscription_identity_type,
        change_kind_field_name,
        source_entity_field_name,
        source_id_field_name,
        entity_result_field_name,
    } = args;
    // Opt-in started signal (#341). The root gains `Started: Boolean` and,
    // when a subscriber passes true, sends one frame with `Started: true` once
    // the stream is authorized and its event receiver is subscribed. The
    // frame type keeps the event's GraphQL name; only the fields a started
    // frame cannot fill (`Action`, `ChangeKind`, `Id`, `Key`) become nullable.
    // The internal event DTO and broadcast channel are unchanged.
    let changed_started = entity_meta.changed_started;
    let changed_frame = quote::format_ident!("{}ChangedFrame", struct_name);
    let changed_payload_type = if changed_started {
        quote! { #changed_frame }
    } else {
        quote! { #changed_event }
    };
    let subscription_started_arg_name = apply_graphql_case("started", argument_case);
    let subscription_started_arg = if changed_started {
        quote! {
            #[__gom_catalogue_type(Option<bool>)]
            #[graphql(name = #subscription_started_arg_name, desc = "Send one frame with Started true once the stream is authorized and listening; every change committed after it is delivered")] started: ::std::option::Option<bool>,
        }
    } else {
        quote! {}
    };
    let subscription_after_arg_name = apply_graphql_case("after", argument_case);
    let (
        subscription_after_arg,
        open_changed,
        after_arg,
        frame_cursor,
        cursor_none,
        replay_adapter,
    ) = if changed_replay {
        (
            quote! {
                #[__gom_catalogue_type(Option<String>)]
                #[graphql(name = #subscription_after_arg_name, desc = "Resume from an opaque Changed cursor on the same server")]
                after: ::std::option::Option<::std::string::String>,
            },
            quote! { open_generated_changed_after },
            quote! { , after },
            quote! { pub cursor: ::std::option::Option<::std::string::String>, },
            quote! { cursor: ::std::option::Option::None, },
            quote! {
                const REPLAY_ROOT: ::std::option::Option<&'static str> = ::std::option::Option::Some(#subscription_name);

                fn with_replay_cursor(mut payload: Self::Payload, cursor: ::std::string::String) -> Self::Payload {
                    payload.cursor = ::std::option::Option::Some(cursor);
                    payload
                }
            },
        )
    } else {
        (
            quote! {},
            quote! { open_generated_changed },
            quote! {},
            quote! {},
            quote! {},
            quote! {},
        )
    };
    let changed_payload_value = if changed_started {
        quote! { #changed_frame::from(__gom_event) }
    } else {
        quote! { __gom_event }
    };
    let changed_frame_object = if changed_started {
        let frame_key_field = if has_composite_primary_key {
            quote! { pub key: ::std::option::Option<#key_type>, }
        } else {
            quote! {}
        };
        let frame_key_from = if has_composite_primary_key {
            quote! { key: ::std::option::Option::Some(event.key), }
        } else {
            quote! {}
        };
        let frame_key_started = if has_composite_primary_key {
            quote! { key: ::std::option::Option::None, }
        } else {
            quote! {}
        };
        let object = crate::wrapper_object::wrapper_object(quote! {
            /// Subscription change event for this entity, or the started frame.
            #[derive(Debug, Clone)]
            #[graphql(name = #changed_event_str, rename_fields = #field_case_rule)]
            pub struct #changed_frame {
                /// True only on the started frame, which carries no change.
                pub started: bool,
                #frame_cursor
                pub action: ::std::option::Option<::graphql_orm::graphql::orm::ChangeAction>,
                #[graphql(name = #change_kind_field_name)]
                pub change_kind: ::std::option::Option<::graphql_orm::graphql::orm::ChangeKind>,
                pub id: ::std::option::Option<#subscription_identity_type>,
                #frame_key_field
                #[graphql(name = #source_entity_field_name)]
                pub source_entity: ::std::option::Option<::std::string::String>,
                #[graphql(name = #source_id_field_name)]
                pub source_id: ::std::option::Option<::std::string::String>,
                pub path: ::std::vec::Vec<::std::string::String>,
                #[graphql(name = #entity_result_field_name)]
                pub entity: ::std::option::Option<#struct_name>,
            }
        });
        quote! {
            #object

            impl ::std::convert::From<#changed_event> for #changed_frame {
                fn from(event: #changed_event) -> Self {
                    Self {
                        started: false,
                        #cursor_none
                        action: ::std::option::Option::Some(event.action),
                        change_kind: ::std::option::Option::Some(event.change_kind),
                        id: ::std::option::Option::Some(event.id),
                        #frame_key_from
                        source_entity: event.source_entity,
                        source_id: event.source_id,
                        path: event.path,
                        entity: event.entity,
                    }
                }
            }

            impl #changed_frame {
                #[doc(hidden)]
                fn __gom_started() -> Self {
                    Self {
                        started: true,
                        #cursor_none
                        action: ::std::option::Option::None,
                        change_kind: ::std::option::Option::None,
                        id: ::std::option::Option::None,
                        #frame_key_started
                        source_entity: ::std::option::Option::None,
                        source_id: ::std::option::Option::None,
                        path: ::std::vec::Vec::new(),
                        entity: ::std::option::Option::None,
                    }
                }
            }
        }
    } else {
        quote! {}
    };
    ChangedFrameEmission {
        changed_started,
        changed_frame,
        changed_payload_type,
        subscription_started_arg,
        subscription_after_arg,
        open_changed,
        after_arg,
        replay_adapter,
        changed_payload_value,
        changed_frame_object,
    }
}

pub(super) struct SubscriptionSurfaceInput<'a> {
    pub(super) entity_meta: &'a EntityMetadata,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) entity_name_lit: &'a str,
    pub(super) entity_result_field_name: &'a str,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) resolver_auth_mode: &'a proc_macro2::TokenStream,
    pub(super) authenticated_directive: &'a proc_macro2::TokenStream,
    pub(super) rls_request_guard: &'a proc_macro2::TokenStream,
    pub(super) subscriptions_disabled: bool,
    pub(super) omitted_subscription_root: &'a proc_macro2::TokenStream,
    pub(super) subscriptions_struct: &'a syn::Ident,
    pub(super) subscription_operation_description: &'a str,
    pub(super) subscription_name: &'a str,
    pub(super) subscription_requires_scopes: &'a proc_macro2::TokenStream,
    pub(super) subscription_scope_enforcement: &'a proc_macro2::TokenStream,
    pub(super) filter_arg_name: &'a str,
    pub(super) filter_arg_description: &'a str,
    pub(super) key_type: &'a syn::Ident,
    pub(super) subscription_key_arg_name: &'a str,
    pub(super) subscription_keys_arg_name: &'a str,
    pub(super) subscription_keys_arg_description: &'a str,
    pub(super) subscription_started_arg: &'a proc_macro2::TokenStream,
    pub(super) subscription_after_arg: &'a proc_macro2::TokenStream,
    pub(super) has_composite_primary_key: bool,
    pub(super) changed_started: bool,
    pub(super) changed_replay: bool,
    pub(super) changed_frame: &'a syn::Ident,
    pub(super) changed_event: &'a syn::Ident,
    pub(super) changed_payload_type: &'a proc_macro2::TokenStream,
    pub(super) changed_payload_value: &'a proc_macro2::TokenStream,
    pub(super) open_changed: &'a proc_macro2::TokenStream,
    pub(super) after_arg: &'a proc_macro2::TokenStream,
    pub(super) replay_adapter: &'a proc_macro2::TokenStream,
    pub(super) changed_where_fields: &'a [(String, String, proc_macro2::TokenStream)],
    pub(super) argument_case: GraphqlNameCase,
}

pub(super) fn emit_generated_subscription_surface(
    args: SubscriptionSurfaceInput<'_>,
) -> proc_macro2::TokenStream {
    let SubscriptionSurfaceInput {
        entity_meta,
        struct_name,
        entity_name_lit,
        entity_result_field_name,
        backend_marker,
        resolver_auth_mode,
        authenticated_directive,
        rls_request_guard,
        subscriptions_disabled,
        omitted_subscription_root,
        subscriptions_struct,
        subscription_operation_description,
        subscription_name,
        subscription_requires_scopes,
        subscription_scope_enforcement,
        filter_arg_name,
        filter_arg_description,
        key_type,
        subscription_key_arg_name,
        subscription_keys_arg_name,
        subscription_keys_arg_description,
        subscription_started_arg,
        subscription_after_arg,
        has_composite_primary_key,
        changed_started,
        changed_replay,
        changed_frame,
        changed_event,
        changed_payload_type,
        changed_payload_value,
        open_changed,
        after_arg,
        replay_adapter,
        changed_where_fields,
        argument_case,
    } = args;
    if subscriptions_disabled {
        omitted_subscription_root.clone()
    } else {
        let subscription_docs = if entity_meta.append_only {
            quote! {}
        } else {
            quote! { /// Generated subscriptions for this entity
            }
        };
        let event_key = if has_composite_primary_key {
            quote! { &event.key }
        } else {
            quote! { &event.id }
        };
        let release_key_field = if has_composite_primary_key {
            quote! { key: event.key.clone(), }
        } else {
            quote! {}
        };
        let started_arg = if changed_started {
            quote! { started.unwrap_or(false) }
        } else {
            quote! { false }
        };
        let started_payload = if changed_started {
            quote! { ::std::option::Option::Some(#changed_frame::__gom_started()) }
        } else {
            quote! { ::std::option::Option::None }
        };
        let key_only_deletes = entity_meta.key_only_deletes.is_some();
        let adapter = quote::format_ident!("__Gom{}ChangedSubscriptionAdapter", struct_name);
        let (where_arg, where_directive, where_adapter, open_subscription) = if changed_where_fields
            .is_empty()
        {
            (
                quote! {},
                quote! {},
                quote! {},
                quote! {
                    ::graphql_orm::graphql::subscriptions::#open_changed::<#backend_marker, #adapter>(
                        ctx, _filter, key, keys, #started_arg #after_arg,
                    ).await
                },
            )
        } else {
            let where_name = apply_graphql_case("where", argument_case);
            let eq_name = apply_graphql_case("eq", selected_field_case());
            let in_name = apply_graphql_case("in", selected_field_case());
            let description = format!(
                "Restrict delivery by {}. Use {} or a list with {} on each field. All predicates must match.",
                changed_where_fields
                    .iter()
                    .map(|(name, _, _)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                eq_name,
                in_name,
            );
            let fields = changed_where_fields.iter().map(|(_, _, field)| field);
            let operands = changed_where_fields.iter().map(|(_, operand, _)| operand);
            let after = if changed_replay {
                quote! { after }
            } else {
                quote! { ::std::option::Option::None }
            };
            (
                quote! {
                    #[__gom_catalogue_type(Option<::graphql_orm::graphql::subscriptions::ChangedWhereInput>)]
                    #[graphql(name = #where_name, desc = #description)]
                    where_input: ::std::option::Option<::graphql_orm::graphql::subscriptions::ChangedWhereInput>,
                },
                quote! {
                    directive = ::graphql_orm::graphql::subscriptions::changed_where_directive::apply(
                        ::std::vec![#(::std::string::String::from(#operands)),*],
                        ::std::string::String::from(#eq_name),
                        ::std::string::String::from(#in_name),
                        ::graphql_orm::db::DEFAULT_SUBSCRIPTION_KEY_LIMIT as u32,
                    ),
                },
                quote! {
                    const WHERE_OPERATORS: (&'static str, &'static str) = (#eq_name, #in_name);

                    fn where_fields() -> &'static [::graphql_orm::graphql::subscriptions::ChangedWhereField<Self::Row>] {
                        &[#(#fields),*]
                    }
                },
                quote! {
                    ::graphql_orm::graphql::subscriptions::open_generated_changed_filtered::<#backend_marker, #adapter>(
                        ctx, _filter, key, keys, #started_arg, #after, where_input,
                    ).await
                },
            )
        };
        // Replay implies Started. With Where the resolver then has eight
        // Rust parameters, each needed to preserve its flat GraphQL surface.
        let where_replay_lint = if changed_replay && !where_arg.is_empty() {
            quote! { #[allow(clippy::too_many_arguments)] }
        } else {
            quote! {}
        };
        quote! {
            #subscription_docs
            #[derive(Default)]
            pub struct #subscriptions_struct;

            #[::graphql_orm::async_graphql::Subscription]
            impl #subscriptions_struct {
                #[doc = #subscription_operation_description]
                #where_replay_lint
                #[graphql(name = #subscription_name, #subscription_requires_scopes #authenticated_directive #where_directive)]
                async fn on_changed(
                    &self,
                    ctx: &::graphql_orm::async_graphql::Context<'_>,
                    #[__gom_catalogue_type(Option<::graphql_orm::graphql::orm::SubscriptionFilterInput>)]
                    #[graphql(name = #filter_arg_name, desc = #filter_arg_description)] _filter: ::std::option::Option<::graphql_orm::graphql::orm::SubscriptionFilterInput>,
                    #[__gom_catalogue_type(Option<#key_type>)]
                    #[graphql(name = #subscription_key_arg_name, desc = "Exact complete primary key to observe")] key: ::std::option::Option<#key_type>,
                    #[__gom_catalogue_type(Option<Vec<#key_type>>)]
                    #[graphql(name = #subscription_keys_arg_name, desc = #subscription_keys_arg_description)] keys: ::std::option::Option<::std::vec::Vec<#key_type>>,
                    #subscription_started_arg
                    #subscription_after_arg
                    #where_arg
                ) -> ::graphql_orm::async_graphql::Result<impl ::graphql_orm::futures::Stream<Item = ::graphql_orm::async_graphql::Result<::graphql_orm::graphql::subscriptions::ChangedPayload<#changed_payload_type>>>> {
                    // Keep the adapter local so private entity and key types stay private.
                    struct #adapter;

                    impl ::graphql_orm::graphql::subscriptions::ChangedSubscriptionAdapter<#backend_marker> for #adapter {
                        type Event = #changed_event;
                        type Row = #struct_name;
                        type Key = #key_type;
                        type Payload = #changed_payload_type;

                        const ENTITY_NAME: &'static str = #entity_name_lit;
                        const ENTITY_FIELD: &'static str = #entity_result_field_name;
                        const KEY_ONLY_DELETES: bool = #key_only_deletes;
                        #replay_adapter
                        #where_adapter

                        fn key_values(key: &Self::Key) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                            #struct_name::__gom_key_values(key)
                        }

                        fn row_key_values(row: &Self::Row) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                            #struct_name::__gom_subscription_key_values(row)
                        }

                        fn event_key(event: &Self::Event) -> &Self::Key {
                            #event_key
                        }

                        fn view(event: &Self::Event) -> ::graphql_orm::graphql::subscriptions::ChangedEventView<'_, Self::Row> {
                            ::graphql_orm::graphql::subscriptions::ChangedEventView {
                                action: event.action,
                                kind: event.change_kind,
                                source_entity: event.source_entity.as_deref(),
                                source_id: event.source_id.as_deref(),
                                path: &event.path,
                                entity: event.entity.as_ref(),
                            }
                        }

                        fn payload(event: &Self::Event, row: ::std::option::Option<Self::Row>) -> Self::Payload {
                            let (source_entity, source_id, path) = if row.is_some() {
                                (event.source_entity.clone(), event.source_id.clone(), event.path.clone())
                            } else {
                                (::std::option::Option::None, ::std::option::Option::None, ::std::vec::Vec::new())
                            };
                            let __gom_event = #changed_event {
                                action: event.action,
                                change_kind: event.change_kind,
                                id: event.id.clone(),
                                #release_key_field
                                source_entity,
                                source_id,
                                path,
                                entity: row,
                            };
                            #changed_payload_value
                        }

                        fn started_payload() -> ::std::option::Option<Self::Payload> {
                            #started_payload
                        }

                        fn authorize_resolver(ctx: &::graphql_orm::async_graphql::Context<'_>) -> ::graphql_orm::async_graphql::Result<()> {
                            let _auth_subject = ::graphql_orm::graphql::auth::enforce_resolver_auth(ctx, #resolver_auth_mode)?; #rls_request_guard
                            #subscription_scope_enforcement
                            ::graphql_orm::graphql::assurance::enforce_resolver_assurance(
                                ctx, ::graphql_orm::graphql::orm::GraphqlOperationKind::Subscription,
                            )
                        }

                        fn authorize_operation(ctx: &::graphql_orm::async_graphql::Context<'_>) -> ::graphql_orm::async_graphql::Result<()> {
                            #struct_name::__gom_authorize_changed_operation(ctx)
                        }
                    }

                    #open_subscription
                }
            }
        }
    }
}

pub(super) struct PropagationAndReadonlyChangedInput<'a> {
    pub(super) entity_meta: &'a EntityMetadata,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) primary_key_fields: &'a [PrimaryKeyField],
    pub(super) key_type: &'a syn::Ident,
    pub(super) has_composite_primary_key: bool,
    pub(super) schema_policy_read_only: bool,
    pub(super) backend_writable: bool,
    pub(super) repository_entity_hook_asks: bool,
    pub(super) subscription_key_visibility: &'a proc_macro2::TokenStream,
    pub(super) propagation_blocks: &'a [proc_macro2::TokenStream],
    pub(super) changed_event: &'a syn::Ident,
    pub(super) changed_event_str: &'a str,
    pub(super) field_case_rule: &'a str,
    pub(super) change_kind_field_name: &'a str,
    pub(super) subscription_identity_type: &'a proc_macro2::TokenStream,
    pub(super) subscription_extra_key_field: &'a proc_macro2::TokenStream,
    pub(super) source_entity_field_name: &'a str,
    pub(super) source_id_field_name: &'a str,
    pub(super) entity_result_field_name: &'a str,
    pub(super) changed_frame_object: &'a proc_macro2::TokenStream,
    pub(super) generated_subscription_surface: &'a proc_macro2::TokenStream,
    pub(super) subscription_key_method: &'a proc_macro2::TokenStream,
    pub(super) propagated_subscription_emitter: &'a proc_macro2::TokenStream,
    pub(super) propagation_entity_key: &'a proc_macro2::TokenStream,
    pub(super) propagated_event_id: &'a proc_macro2::TokenStream,
    pub(super) subscription_key_initializer: &'a proc_macro2::TokenStream,
    pub(super) pk_id_for_entity: &'a proc_macro2::TokenStream,
    pub(super) changed_replay: bool,
}

pub(super) fn emit_propagation_and_readonly_changed(
    args: PropagationAndReadonlyChangedInput<'_>,
) -> (
    proc_macro2::TokenStream,
    proc_macro2::TokenStream,
    Option<proc_macro2::TokenStream>,
) {
    let PropagationAndReadonlyChangedInput {
        entity_meta,
        struct_name,
        backend_marker,
        primary_key_fields,
        key_type,
        has_composite_primary_key,
        schema_policy_read_only,
        backend_writable,
        repository_entity_hook_asks,
        subscription_key_visibility,
        propagation_blocks,
        changed_event,
        changed_event_str,
        field_case_rule,
        change_kind_field_name,
        subscription_identity_type,
        subscription_extra_key_field,
        source_entity_field_name,
        source_id_field_name,
        entity_result_field_name,
        changed_frame_object,
        generated_subscription_surface,
        subscription_key_method,
        propagated_subscription_emitter,
        propagation_entity_key,
        propagated_event_id,
        subscription_key_initializer,
        pk_id_for_entity,
        changed_replay,
    } = args;
    let propagation_body = if propagation_blocks.is_empty() {
        quote! {
            let _ = (hook_ctx, action, entity, source_entity, source_id, path, visited, provenance, companion_origin, request, deleted_image);
            ::std::boxed::Box::pin(::std::future::ready(::std::result::Result::Ok(())))
        }
    } else {
        quote! {
            ::std::boxed::Box::pin(async move {
                let _ = deleted_image;
                if provenance.len() >= ::graphql_orm::graphql::subscriptions::MAX_SUBSCRIPTION_PROVENANCE_HOPS
                        || visited.len() >= ::graphql_orm::graphql::subscriptions::MAX_SUBSCRIPTION_PROPAGATION_EVENTS { return ::std::result::Result::Ok(()); }
                #(#propagation_blocks)*
                ::std::result::Result::Ok(())
            })
        }
    };
    let generated_propagation_driver = quote! {
            #[doc(hidden)]
            #[allow(clippy::too_many_arguments)]
            #subscription_key_visibility fn __gom_propagate_changed_event<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                entity: &'a Self,
                deleted_image: ::std::option::Option<&'a Self>,
                source_entity: &'a str,
                source_id: &'a str,
                path: ::std::vec::Vec<::std::string::String>,
                visited: &'a mut ::std::collections::HashSet<::std::string::String>,
                provenance: &'a [::graphql_orm::graphql::subscriptions::SubscriptionEventSource<#backend_marker>],
                companion_origin: bool,
                request: ::std::option::Option<&'a ::graphql_orm::async_graphql::Context<'a>>,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                #propagation_body
            }

    };
    let readonly_composite_changed = if (has_composite_primary_key
        || schema_policy_read_only
        || !backend_writable)
        && !entity_meta.append_only
    {
        let changed_event_object = crate::wrapper_object::wrapper_object(quote! {
            #[derive(Debug, Clone, ::graphql_orm::serde::Serialize, ::graphql_orm::serde::Deserialize)]
            #[serde(crate = "::graphql_orm::serde")]
            #[graphql(name = #changed_event_str, rename_fields = #field_case_rule)]
            pub struct #changed_event {
                pub action: ::graphql_orm::graphql::orm::ChangeAction,
                #[graphql(name = #change_kind_field_name)]
                pub change_kind: ::graphql_orm::graphql::orm::ChangeKind,
                pub id: #subscription_identity_type,
                #subscription_extra_key_field
                #[graphql(name = #source_entity_field_name)]
                pub source_entity: ::std::option::Option<::std::string::String>,
                #[graphql(name = #source_id_field_name)]
                pub source_id: ::std::option::Option<::std::string::String>,
                pub path: ::std::vec::Vec<::std::string::String>,
                #[graphql(name = #entity_result_field_name)]
                pub entity: ::std::option::Option<#struct_name>,
            }
        });
        let companion_target_impl = if entity_meta.changed_source_companion.is_some() {
            let pk_types = primary_key_fields.iter().map(|field| &field.field_type);
            let has_relations = !propagation_blocks.is_empty();
            let record = has_relations.then(|| {
                quote! {
                    Self::__gom_record_relation_write(hook_ctx, action, before, after)?;
                }
            });
            let transitions = has_relations.then(|| {
                quote! {
                    Self::__gom_propagate_relation_transitions(
                        hook_ctx, action, before, entity, source_entity, source_id, visited, true, ::std::option::Option::None,
                    ).await?;
                }
            });
            let companion_source_id_expr = if has_composite_primary_key {
                quote! {
                    ::graphql_orm::graphql::orm::composite_key_id(
                        &Self::__gom_subscription_key_values(self)
                    )
                }
            } else {
                quote! {
                    let entity = self;
                    #pk_id_for_entity
                }
            };
            let companion_publish_replay = if changed_replay {
                quote! {
                    fn __gom_companion_publish_replay(
                    ) -> ::std::option::Option<
                        ::graphql_orm::graphql::subscriptions::CompanionReplayPublisher<
                            Self::ChangedEvent,
                            #backend_marker,
                        >,
                    > {
                        ::std::option::Option::Some(Self::__gom_publish_changed_replay)
                    }
                }
            } else {
                quote! {}
            };
            quote! {
                impl ::graphql_orm::graphql::subscriptions::__ChangedCompanionTarget<#backend_marker>
                    for #struct_name
                {
                    type ChangedEvent = #changed_event;
                    type PrimaryKey = (#(#pk_types,)*);
                    const HAS_RELATIONS: bool = #has_relations;

                    fn __gom_companion_key_values(
                        &self,
                    ) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                        Self::__gom_subscription_key_values(self)
                    }

                    fn __gom_companion_direct_event(
                        &self,
                        action: ::graphql_orm::graphql::orm::ChangeAction,
                    ) -> Self::ChangedEvent {
                        let entity = self;
                        let id = #propagation_entity_key;
                        #changed_event {
                            action,
                            change_kind: ::graphql_orm::graphql::orm::ChangeKind::Direct,
                            id: #propagated_event_id,
                            #subscription_key_initializer
                            source_entity: ::std::option::Option::None,
                            source_id: ::std::option::Option::None,
                            path: ::std::vec::Vec::new(),
                            entity: ::std::option::Option::None,
                        }
                    }

                    fn __gom_companion_source_id(&self) -> ::std::string::String {
                        #companion_source_id_expr
                    }

                    #[allow(unused_variables)]
                    fn __gom_record_companion_write(
                        hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                        action: ::graphql_orm::graphql::orm::ChangeAction,
                        before: ::std::option::Option<&Self>,
                        after: ::std::option::Option<&Self>,
                    ) -> ::graphql_orm::Result<()> {
                        #record
                        ::std::result::Result::Ok(())
                    }

                    #[allow(unused_variables)]
                    fn __gom_propagate_companion<'a>(
                        hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                        action: ::graphql_orm::graphql::orm::ChangeAction,
                        before: ::std::option::Option<&'a Self>,
                        entity: &'a Self,
                        source_id: &'a str,
                        visited: &'a mut ::std::collections::HashSet<::std::string::String>,
                    ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<()>> {
                        ::std::boxed::Box::pin(async move {
                            let source_entity = <Self as ::graphql_orm::graphql::orm::Entity>::entity_name();
                            Self::__gom_propagate_changed_event(
                                hook_ctx, action, entity, ::std::option::Option::None, source_entity, source_id,
                                ::std::vec::Vec::new(), visited, &[], true, ::std::option::Option::None,
                            ).await?;
                            #transitions
                            ::std::result::Result::Ok(())
                        })
                    }

                    #companion_publish_replay
                }
            }
        } else {
            quote! {}
        };
        quote! {
            #changed_event_object
            #changed_frame_object
            #generated_subscription_surface
            impl #struct_name {
                #subscription_key_method
                #propagated_subscription_emitter
                #generated_propagation_driver
            }
            #companion_target_impl
        }
    } else {
        quote! {}
    };

    let computed_field_invalidation_target = (!repository_entity_hook_asks).then(|| quote! {
        impl ::graphql_orm::graphql::subscriptions::ComputedFieldInvalidationTarget<#backend_marker, #key_type> for #struct_name {
            fn invalidation_key_values(key: &#key_type) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                Self::__gom_key_values(key)
            }

            fn invalidation_row_key_values(&self) -> ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> {
                Self::__gom_subscription_key_values(self)
            }

            fn authorize_invalidation_target_operation(ctx: &::graphql_orm::async_graphql::Context<'_>)
                -> ::graphql_orm::async_graphql::Result<()> {
                Self::__gom_authorize_changed_operation(ctx)
            }
        }
    });
    (
        generated_propagation_driver,
        readonly_composite_changed,
        computed_field_invalidation_target,
    )
}
