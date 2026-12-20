use super::field_attrs::parse_relation_columns;
use super::helpers::{validate_semantic_classification, validate_semantic_description};
use super::metadata::{
    ConditionalIndexMetadata, EntityMetadata, FederationKeyMetadata, LifetimeMetadata,
    OrderExpressionMetadata, OrdinaryIndexDirection, OrdinaryIndexMetadata, ProjectionMetadata,
    SearchEntityMetadata, TRANSIENT_INPUT_DEFAULT_MAX_BYTES, TRANSIENT_INPUT_DEFAULT_MAX_NODES,
    TRANSIENT_INPUT_MAX_BYTES_CEILING, TRANSIENT_INPUT_MAX_NODES_CEILING, TransientInputMetadata,
    TransientInputOperations, UpdateAssuranceMetadata, UpsertBoundKeyMetadata,
    UpsertTargetMetadata,
};
use super::policy_rls::{parse_rls_metadata, validate_resolver_auth_mode, validate_schema_policy};
use super::visibility::skip_foreign_option;
use syn::parse::ParseStream;
use syn::spanned::Spanned;

fn is_assurance_policy_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        })
}

pub(crate) fn parse_entity_metadata(attrs: &[syn::Attribute]) -> syn::Result<EntityMetadata> {
    let mut metadata = EntityMetadata::default();
    let mut entity_attribute: Option<&'static str> = None;

    for attr in attrs {
        let attribute_name = if attr.path().is_ident("graphql_entity") {
            Some("graphql_entity")
        } else if attr.path().is_ident("repository_entity") {
            Some("repository_entity")
        } else {
            None
        };
        if let Some(attribute_name) = attribute_name {
            if let Some(previous) = entity_attribute {
                return Err(syn::Error::new_spanned(
                    attr,
                    format!(
                        "entity declarations may use only one surface attribute; found both #[{previous}] and #[{attribute_name}]"
                    ),
                ));
            }
            entity_attribute = Some(attribute_name);
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("stable_type_id") {
                    if metadata.stable_type_id.is_some() {
                        return Err(meta.error("stable_type_id may only be declared once per entity"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    let value = lit.value();
                    if value.is_empty() || value.len() > 1024
                        || !value.bytes().all(|byte| byte.is_ascii_graphic())
                    {
                        return Err(syn::Error::new(lit.span(),
                            "stable_type_id must contain 1–1024 printable ASCII bytes without whitespace or control characters"));
                    }
                    metadata.stable_type_id = Some(value);
                } else if meta.path.is_ident("propagate_change_action") {
                    return Err(meta.error("propagate_change_action belongs inside #[relation(...)]"));
                } else if meta.path.is_ident("table") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    metadata.table_name = Some(lit.value());
                    metadata.table_span = Some(lit.span());
                } else if meta.path.is_ident("backend") {
                    metadata.backend = Some(meta.value()?.parse()?);
                } else if meta.path.is_ident("plural") {
                    metadata.plural_name = Some(meta.value()?.parse()?);
                } else if meta.path.is_ident("description") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    validate_semantic_description(&lit.value(), lit.span())?;
                    metadata.description = Some(lit.value());
                } else if meta.path.is_ident("classification") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    validate_semantic_classification(&lit.value(), lit.span())?;
                    metadata.classification = lit.value();
                } else if meta.path.is_ident("default_sort") {
                    metadata.default_sort = Some(meta.value()?.parse()?);
                } else if meta.path.is_ident("schema_policy") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    let value = lit.value();
                    validate_schema_policy(&value, lit.span())?;
                    metadata.schema_policy = Some(value);
                } else if meta.path.is_ident("auth") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    let value = lit.value();
                    validate_resolver_auth_mode(&value, lit.span())?;
                    metadata.auth = Some(value);
                } else if meta.path.is_ident("schema_only") {
                    let value = meta.value()?;
                    let lit: syn::LitBool = value.parse()?;
                    metadata.schema_only = lit.value;
                } else if meta.path.is_ident("append_only") {
                    let value = meta.value()?;
                    let lit: syn::LitBool = value.parse()?;
                    metadata.append_only = lit.value;
                } else if meta.path.is_ident("nested_create_keys") {
                    if attribute_name != "graphql_entity" || metadata.nested_create_keys.is_some() {
                        return Err(meta.error("nested_create_keys requires a single declaration on a GraphQL entity"));
                    }
                    let names = parse_relation_columns(meta.value()?)?;
                    if names.is_empty() || names.iter().enumerate().any(|(index, name)| names[..index].contains(name)) {
                        return Err(meta.error("nested_create_keys requires distinct field names"));
                    }
                    metadata.nested_create_keys = Some((names, meta.path.span()));
                } else if meta.path.is_ident("dependent_deletes") {
                    metadata.dependent_deletes = true;
                } else if meta.path.is_ident("mutation_error_codes") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("mutation_error_codes requires a GraphQL entity"));
                    }
                    if metadata.mutation_error_codes {
                        return Err(meta.error("mutation_error_codes may only be declared once"));
                    }
                    metadata.mutation_error_codes = true;
                } else if meta.path.is_ident("exact_string_filters") {
                    let value: syn::LitBool = meta.value()?.parse()?;
                    metadata.exact_string_filters = value.value;
                } else if meta.path.is_ident("retention_purge") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    if lit.value().trim().is_empty() {
                        return Err(syn::Error::new(
                            lit.span(),
                            "retention_purge requires a non-empty dedicated policy key",
                        ));
                    }
                    metadata.retention_policy = Some(lit.value());
                } else if meta.path.is_ident("repository_mutations") {
                    let value = meta.value()?;
                    let lit: syn::LitBool = value.parse()?;
                    metadata.repository_mutations = lit.value;
                } else if meta.path.is_ident("aggregate") {
                    let value = meta.value()?;
                    let lit: syn::LitBool = value.parse()?;
                    metadata.aggregate = lit.value;
                } else if meta.path.is_ident("aggregate_source") {
                    let value = meta.value()?;
                    let lit: syn::LitBool = value.parse()?;
                    metadata.aggregate_source = lit.value;
                } else if meta.path.is_ident("changed_started") {
                    let value = meta.value()?;
                    let lit: syn::LitBool = value.parse()?;
                    metadata.changed_started = lit.value;
                } else if meta.path.is_ident("changed_replay") {
                    let lit: syn::LitBool = meta.value()?.parse()?;
                    if lit.value {
                        metadata.changed_replay = Some(lit.span());
                    }
                } else if meta.path.is_ident("update_expected_version") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("update_expected_version requires a GraphQL entity"));
                    }
                    if metadata.update_expected_version_required.is_some() {
                        return Err(meta.error("update_expected_version may only be declared once per entity"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    if lit.value() != "required" {
                        return Err(syn::Error::new(
                            lit.span(),
                            "update_expected_version accepts only \"required\"; omit it to keep ExpectedVersion optional",
                        ));
                    }
                    metadata.update_expected_version_required = Some(lit.span());
                } else if meta.path.is_ident("delete_expected_version") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("delete_expected_version requires a GraphQL entity"));
                    }
                    if metadata.delete_expected_version_required.is_some() {
                        return Err(meta.error("delete_expected_version may only be declared once per entity"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    if lit.value() != "required" {
                        return Err(syn::Error::new(
                            lit.span(),
                            "delete_expected_version accepts only \"required\"; omit it to keep ExpectedVersion optional",
                        ));
                    }
                    metadata.delete_expected_version_required = Some(lit.span());
                } else if meta.path.is_ident("update_assurance") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("update_assurance requires a GraphQL entity"));
                    }
                    if metadata.update_assurance.is_some() {
                        return Err(meta.error("update_assurance may only be declared once per entity"));
                    }
                    let span = meta.path.span();
                    let mut select = None;
                    let mut levels: Option<Vec<String>> = None;
                    meta.parse_nested_meta(|option| {
                        if option.path.is_ident("select") {
                            if select.is_some() {
                                return Err(option.error("update_assurance select may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            select = Some(lit.parse::<syn::Path>()?);
                        } else if option.path.is_ident("levels") {
                            if levels.is_some() {
                                return Err(option.error("update_assurance levels may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            let mut parsed = Vec::new();
                            for level in lit.value().split(',').map(str::trim) {
                                if !is_assurance_policy_id(level) {
                                    return Err(syn::Error::new(
                                        lit.span(),
                                        "update_assurance levels must be comma-separated assurance policy IDs (ASCII letters, digits, - _ . : /, at most 128 bytes each)",
                                    ));
                                }
                                if parsed.iter().any(|existing| existing == level) {
                                    return Err(syn::Error::new(lit.span(), "update_assurance levels must not repeat a level"));
                                }
                                parsed.push(level.to_owned());
                            }
                            levels = Some(parsed);
                        } else {
                            return Err(option.error("unsupported update_assurance option; expected select or levels"));
                        }
                        Ok(())
                    })?;
                    let select = select.ok_or_else(|| {
                        syn::Error::new(span, "update_assurance requires select = \"<path to selector fn>\"")
                    })?;
                    let levels = levels.ok_or_else(|| {
                        syn::Error::new(span, "update_assurance requires levels = \"<policy id>,<policy id>\"")
                    })?;
                    metadata.update_assurance = Some(UpdateAssuranceMetadata { select, levels, span });
                } else if meta.path.is_ident("upsert_bound_key") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("upsert_bound_key requires a GraphQL entity; repository code supplies a private key in its create input"));
                    }
                    let span = meta.path.span();
                    let mut field = None;
                    let mut binding = None;
                    meta.parse_nested_meta(|option| {
                        if option.path.is_ident("field") {
                            if field.is_some() {
                                return Err(option.error("upsert_bound_key field may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            field = Some(lit.value());
                        } else if option.path.is_ident("binding") {
                            if binding.is_some() {
                                return Err(option.error("upsert_bound_key binding may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            binding = Some(lit.parse::<syn::Type>()?);
                        } else {
                            return Err(option.error("unsupported upsert_bound_key option; expected field or binding"));
                        }
                        Ok(())
                    })?;
                    let field = field.ok_or_else(|| {
                        syn::Error::new(span, "upsert_bound_key requires field = \"<conflict-key field>\"")
                    })?;
                    let binding = binding.ok_or_else(|| {
                        syn::Error::new(span, "upsert_bound_key requires binding = \"<path to a PrincipalKeyBinding type>\"")
                    })?;
                    if metadata.upsert_bound_keys.iter().any(|key| key.field == field) {
                        return Err(syn::Error::new(span, "upsert_bound_key may bind each conflict-key field only once"));
                    }
                    metadata.upsert_bound_keys.push(UpsertBoundKeyMetadata { field, binding, span });
                } else if meta.path.is_ident("transient_input") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("transient_input requires a GraphQL entity; transaction code calls MutationContext::set_transient_input"));
                    }
                    if metadata.transient_input.is_some() {
                        return Err(meta.error("transient_input may only be declared once per entity"));
                    }
                    let span = meta.path.span();
                    let mut ty = None;
                    let mut name: Option<(String, proc_macro2::Span)> = None;
                    let mut on: Option<(TransientInputOperations, proc_macro2::Span)> = None;
                    let mut required = None;
                    let mut prepare_create = None;
                    let mut max_bytes = None;
                    let mut max_nodes = None;
                    meta.parse_nested_meta(|option| {
                        if option.path.is_ident("type") {
                            if ty.is_some() {
                                return Err(option.error("transient_input type may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            ty = Some(lit.parse::<syn::Type>()?);
                        } else if option.path.is_ident("name") {
                            if name.is_some() {
                                return Err(option.error("transient_input name may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            let value = lit.value();
                            let mut characters = value.chars();
                            let valid = characters
                                .next()
                                .is_some_and(|first| first.is_ascii_alphabetic())
                                && characters.all(|character| character.is_ascii_alphanumeric() || character == '_');
                            if !valid || value.eq_ignore_ascii_case("input") {
                                return Err(syn::Error::new(
                                    lit.span(),
                                    "transient_input name must be an ASCII GraphQL argument name other than `input`",
                                ));
                            }
                            name = Some((value, lit.span()));
                        } else if option.path.is_ident("on") {
                            if on.is_some() {
                                return Err(option.error("transient_input on may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            let value = lit.value();
                            if value.trim().is_empty() {
                                return Err(syn::Error::new(
                                    lit.span(),
                                    "transient_input on must select at least one of create, update, delete, upsert",
                                ));
                            }
                            let mut ops = TransientInputOperations::default();
                            for item in value.split(',').map(str::trim) {
                                let slot = match item {
                                    "create" => &mut ops.create,
                                    "update" => &mut ops.update,
                                    "delete" => &mut ops.delete,
                                    "upsert" => &mut ops.upsert,
                                    _ => {
                                        return Err(syn::Error::new(
                                            lit.span(),
                                            "transient_input on accepts create, update, delete, upsert",
                                        ));
                                    }
                                };
                                if *slot {
                                    return Err(syn::Error::new(
                                        lit.span(),
                                        "transient_input on must not repeat a mutation",
                                    ));
                                }
                                *slot = true;
                            }
                            on = Some((ops, lit.span()));
                        } else if option.path.is_ident("prepare_create") {
                            if prepare_create.is_some() {
                                return Err(option.error("transient_input prepare_create may only be declared once"));
                            }
                            let lit: syn::LitStr = option.value()?.parse()?;
                            prepare_create = Some(lit.parse::<syn::Path>()?);
                        } else if option.path.is_ident("required") {
                            if required.is_some() {
                                return Err(option.error("transient_input required may only be declared once"));
                            }
                            let lit: syn::LitBool = option.value()?.parse()?;
                            required = Some(lit.value);
                        } else if option.path.is_ident("max_bytes") || option.path.is_ident("max_nodes") {
                            let bytes = option.path.is_ident("max_bytes");
                            let (slot, ceiling) = if bytes {
                                (&mut max_bytes, TRANSIENT_INPUT_MAX_BYTES_CEILING)
                            } else {
                                (&mut max_nodes, TRANSIENT_INPUT_MAX_NODES_CEILING)
                            };
                            if slot.is_some() {
                                return Err(option.error("transient_input size limits may only be declared once each"));
                            }
                            let lit: syn::LitInt = option.value()?.parse()?;
                            let value = lit.base10_parse::<usize>()?;
                            if value == 0 || value > ceiling {
                                return Err(syn::Error::new(
                                    lit.span(),
                                    format!(
                                        "transient_input {} must be between 1 and {ceiling}",
                                        if bytes { "max_bytes" } else { "max_nodes" }
                                    ),
                                ));
                            }
                            *slot = Some(value);
                        } else {
                            return Err(option.error("unsupported transient_input option; expected type, on, name, required, prepare_create, max_bytes or max_nodes"));
                        }
                        Ok(())
                    })?;
                    let ty = ty.ok_or_else(|| {
                        syn::Error::new(span, "transient_input requires type = \"<path to an InputType>\"")
                    })?;
                    let (on, on_span) = on.ok_or_else(|| {
                        syn::Error::new(
                            span,
                            "transient_input requires on = \"create,update,delete,upsert\": name the generated mutation(s) that carry it",
                        )
                    })?;
                    let (name, name_span) = name.unwrap_or_else(|| ("transient".to_owned(), span));
                    metadata.transient_input = Some(TransientInputMetadata {
                        ty,
                        name,
                        name_span,
                        on,
                        on_span,
                        prepare_create,
                        required: required.unwrap_or(true),
                        max_bytes: max_bytes.unwrap_or(TRANSIENT_INPUT_DEFAULT_MAX_BYTES),
                        max_nodes: max_nodes.unwrap_or(TRANSIENT_INPUT_DEFAULT_MAX_NODES),
                        span,
                    });
                } else if meta.path.is_ident("upsert_acknowledge") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("upsert_acknowledge requires a GraphQL entity"));
                    }
                    if metadata.upsert_acknowledge.is_some() {
                        return Err(meta.error("upsert_acknowledge may only be declared once per entity"));
                    }
                    let lit: syn::LitBool = meta.value()?.parse()?;
                    if !lit.value {
                        return Err(syn::Error::new(lit.span(), "upsert_acknowledge accepts only true; omit it to keep every upsert a write"));
                    }
                    metadata.upsert_acknowledge = Some(meta.path.span());
                } else if meta.path.is_ident("create_receipt") || meta.path.is_ident("external_create_receipt") {
                    metadata.external_create_receipt = meta.path.is_ident("external_create_receipt");
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("create_receipt requires a GraphQL entity"));
                    }
                    if metadata.create_receipt.is_some() {
                        return Err(meta.error("a create receipt may only be declared once per entity (create_receipt or external_create_receipt)"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    metadata.create_receipt = Some(lit.parse()?);
                } else if meta.path.is_ident("create_acknowledge") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("create_acknowledge requires a GraphQL entity"));
                    }
                    if metadata.create_acknowledge.is_some() {
                        return Err(meta.error("create_acknowledge may only be declared once per entity"));
                    }
                    let lit: syn::LitBool = meta.value()?.parse()?;
                    if !lit.value {
                        return Err(syn::Error::new(lit.span(), "create_acknowledge accepts only true; omit it to keep every create a write"));
                    }
                    metadata.create_acknowledge = Some(meta.path.span());
                } else if meta.path.is_ident("lifetime") {
                    if metadata.lifetime.is_some() {
                        return Err(meta.error("lifetime may only be declared once per entity"));
                    }
                    let span = meta.path.span();
                    let mut field = None;
                    let mut format = None;
                    meta.parse_nested_meta(|option| {
                        if option.path.is_ident("field") {
                            let lit: syn::LitStr = option.value()?.parse()?;
                            field = Some(lit.value());
                        } else if option.path.is_ident("format") {
                            let lit: syn::LitStr = option.value()?.parse()?;
                            if !matches!(
                                lit.value().as_str(),
                                "rfc3339_utc" | "unix_seconds" | "unix_milliseconds" | "sqlite_utc_text"
                            ) {
                                return Err(syn::Error::new(
                                    lit.span(),
                                    "lifetime format accepts rfc3339_utc, unix_seconds, unix_milliseconds or sqlite_utc_text",
                                ));
                            }
                            format = Some(lit.value());
                        } else {
                            return Err(option.error("unsupported lifetime option; expected field or format"));
                        }
                        Ok(())
                    })?;
                    let field = field.ok_or_else(|| {
                        syn::Error::new(span, "lifetime requires field = \"<rust field name>\"")
                    })?;
                    metadata.lifetime = Some(LifetimeMetadata { field, format, span });
                } else if meta.path.is_ident("ai_mutations") {
                    meta.parse_nested_meta(|operation| {
                        let Some(category) = operation.path.get_ident().map(ToString::to_string)
                        else {
                            return Err(operation.error(
                                "AI mutation category must be a simple identifier",
                            ));
                        };
                        if !matches!(
                            category.as_str(),
                            "create"
                                | "upsert"
                                | "update"
                                | "update_many"
                                | "delete"
                                | "delete_many"
                        ) {
                            return Err(operation.error(
                                "AI mutation category must be create, upsert, update, update_many, delete, or delete_many",
                            ));
                        }
                        let value = operation.value()?;
                        let lit: syn::LitStr = value.parse()?;
                        let policy = lit.value();
                        if !matches!(
                            policy.as_str(),
                            "automatic" | "approval_required" | "prohibited"
                        ) {
                            return Err(syn::Error::new(
                                lit.span(),
                                "AI mutation policy must be automatic, approval_required, or prohibited",
                            ));
                        }
                        if metadata
                            .ai_mutations
                            .insert(category.clone(), policy)
                            .is_some()
                        {
                            return Err(operation.error(format!(
                                "duplicate AI mutation category `{category}`"
                            )));
                        }
                        Ok(())
                    })?;
                } else if meta.path.is_ident("query_shapes") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("query_shapes requires a GraphQL entity"));
                    }
                    if metadata.query_shapes.is_some() {
                        return Err(meta.error("query_shapes may only be declared once"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    let mut shapes = Vec::new();
                    for shape in lit.value().split(',').map(str::trim) {
                        if !matches!(shape, "single" | "list" | "keyset" | "scan" | "search" | "aggregate") {
                            return Err(syn::Error::new(lit.span(), "query_shapes accepts single, list, keyset, scan, search, aggregate"));
                        }
                        if shapes.iter().any(|existing| existing == shape) {
                            return Err(syn::Error::new(lit.span(), "query_shapes must not repeat a shape"));
                        }
                        shapes.push(shape.to_owned());
                    }
                    shapes.sort();
                    metadata.query_shapes_span = Some(lit.span());
                    metadata.query_shapes = Some(shapes);
                } else if meta.path.is_ident("queries")
                    || meta.path.is_ident("mutations")
                    || meta.path.is_ident("subscriptions")
                {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("generated root options require a GraphQL entity"));
                    }
                    let setting = if meta.path.is_ident("queries") {
                        &mut metadata.queries
                    } else if meta.path.is_ident("mutations") {
                        &mut metadata.mutations
                    } else {
                        &mut metadata.subscriptions
                    };
                    if setting.is_some() {
                        return Err(meta.error("generated root option may only be declared once"));
                    }
                    *setting = Some(meta.value()?.parse()?);
                } else if meta.path.is_ident("mutation_shapes") {
                    if attribute_name == "repository_entity" {
                        return Err(meta.error("mutation_shapes requires a GraphQL entity"));
                    }
                    if metadata.mutation_shapes.is_some() {
                        return Err(meta.error("mutation_shapes may only be declared once"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    let value = lit.value();
                    if value.trim().is_empty() {
                        return Err(syn::Error::new(
                            lit.span(),
                            "mutation_shapes must select at least one shape; omit it to keep every mutation, or remove the entity's mutations with schema_roots! generated_mutations",
                        ));
                    }
                    let mut shapes = Vec::new();
                    for shape in value.split(',').map(str::trim) {
                        if !matches!(
                            shape,
                            "create" | "upsert" | "update" | "update_many" | "delete" | "delete_many"
                        ) {
                            return Err(syn::Error::new(
                                lit.span(),
                                "mutation_shapes accepts create, upsert, update, update_many, delete, delete_many",
                            ));
                        }
                        if shapes.iter().any(|existing| existing == shape) {
                            return Err(syn::Error::new(
                                lit.span(),
                                "mutation_shapes must not repeat a shape",
                            ));
                        }
                        shapes.push(shape.to_owned());
                    }
                    shapes.sort();
                    metadata.mutation_shapes_span = Some(lit.span());
                    metadata.mutation_shapes = Some(shapes);
                } else if meta.path.is_ident("keyset") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    metadata.keyset_span = Some(lit.span());
                    metadata.keyset = Some(lit.value());
                } else if meta.path.is_ident("backup") {
                    let value = meta.value()?;
                    let lit: syn::LitBool = value.parse()?;
                    metadata.backup_enabled = Some(lit.value);
                } else if meta.path.is_ident("backup_export_order") {
                    let value = meta.value()?;
                    let lit: syn::LitInt = value.parse()?;
                    metadata.backup_export_order = Some(lit.base10_parse()?);
                } else if meta.path.is_ident("backup_restore_order") {
                    let value = meta.value()?;
                    let lit: syn::LitInt = value.parse()?;
                    metadata.backup_restore_order = Some(lit.base10_parse()?);
                } else if meta.path.is_ident("read_policy") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    metadata.read_policy = Some(lit.value());
                } else if meta.path.is_ident("write_policy") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    metadata.write_policy = Some(lit.value());
                } else if meta.path.is_ident("policy") {
                    if metadata.policy_open {
                        return Err(meta.error("policy may only be declared once per entity"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    if lit.value() != "open" {
                        return Err(syn::Error::new(
                            lit.span(),
                            "policy accepts only \"open\": it records that the entity deliberately declares no read_policy or write_policy",
                        ));
                    }
                    metadata.policy_open = true;
                } else if meta.path.is_ident("notify") || meta.path.is_ident("notify_with") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    metadata.notify_handler = Some(lit);
                } else if meta.path.is_ident("notify_on_error") {
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    metadata.notify_report_errors = match lit.value().as_str() {
                        "report" => true,
                        "propagate" => false,
                        _ => return Err(syn::Error::new(lit.span(), "notify_on_error must be propagate or report")),
                    };
                } else if meta.path.is_ident("upsert") {
                    if metadata.upsert.is_some() {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "graphql_entity upsert may only be declared once per entity",
                        ));
                    }
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    let cols = lit
                        .value()
                        .split(',')
                        .map(|c| c.trim().to_string())
                        .filter(|c| !c.is_empty())
                        .collect::<Vec<_>>();
                    if cols.is_empty() {
                        return Err(syn::Error::new(
                            lit.span(),
                            "upsert must include at least one column",
                        ));
                    }
                    metadata.upsert = Some(UpsertTargetMetadata {
                        columns: cols,
                        span: lit.span(),
                    });
                } else if meta.path.is_ident("key_only_deletes") {
                    if attribute_name == "repository_entity" {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "key_only_deletes requires a GraphQL entity; repository-only entities have no Changed subscription",
                        ));
                    }
                    metadata.key_only_deletes = Some(meta.path.span());
                } else if meta.path.is_ident("changed_companions") {
                    if metadata.changed_companions_span.is_some() {
                        return Err(meta.error("changed_companions may only be declared once per entity"));
                    }
                    let companions = parse_type_path_array_expr(
                        meta.value()?,
                        "changed_companions must be an array of Rust type paths or string literals naming companion projection types",
                    )?;
                    if companions.is_empty() {
                        return Err(meta.error("changed_companions must name at least one companion projection type"));
                    }
                    let mut seen = std::collections::BTreeSet::new();
                    for (path, span) in &companions {
                        let key = quote::quote!(#path).to_string();
                        if !seen.insert(key) {
                            return Err(syn::Error::new(
                                *span,
                                "changed_companions must not repeat a companion projection type",
                            ));
                        }
                    }
                    metadata.changed_companions_span = Some(meta.path.span());
                    metadata.changed_companions = companions;
                } else if meta.path.is_ident("changed_source") {
                    if attribute_name == "repository_entity" {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "changed_source requires a GraphQL entity; repository-only entities have no Changed subscription",
                        ));
                    }
                    if metadata.changed_source_companion.is_some() {
                        return Err(meta.error("changed_source may only be declared once per entity"));
                    }
                    let lit: syn::LitStr = meta.value()?.parse()?;
                    if lit.value() != "companion" {
                        return Err(syn::Error::new(
                            lit.span(),
                            "changed_source accepts only \"companion\"",
                        ));
                    }
                    metadata.changed_source_companion = Some(lit.span());
                } else if meta.path.is_ident("node_id") {
                    if attribute_name == "repository_entity" {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "node_id requires a GraphQL entity; repository-only entities have no GraphQL object to identify",
                        ));
                    }
                    if metadata.node_id.is_some() {
                        return Err(syn::Error::new(meta.path.span(), "duplicate node_id"));
                    }
                    metadata.node_id = Some(meta.path.span());
                } else if meta.path.is_ident("federation_key") {
                    if attribute_name == "repository_entity" {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "federation_key requires a GraphQL entity; repository-only entities have no GraphQL object to resolve",
                        ));
                    }
                    let mut key = FederationKeyMetadata {
                        fields: None,
                        assume_unique: false,
                        span: meta.path.span(),
                    };
                    if meta.input.peek(syn::token::Paren) {
                        meta.parse_nested_meta(|option| {
                            if option.path.is_ident("fields") {
                                if key.fields.is_some() {
                                    return Err(syn::Error::new(
                                        option.path.span(),
                                        "federation_key accepts one fields list",
                                    ));
                                }
                                let value = option.value()?;
                                let fields = parse_string_array_expr(
                                    value,
                                    "federation_key fields must be an array of GraphQL field names",
                                )?;
                                if fields.is_empty() {
                                    return Err(syn::Error::new(
                                        option.path.span(),
                                        "federation_key fields must name at least one GraphQL field",
                                    ));
                                }
                                key.fields = Some(fields);
                            } else if option.path.is_ident("assume_unique") {
                                let value = option.value()?;
                                let lit: syn::LitBool = value.parse()?;
                                key.assume_unique = lit.value;
                            } else {
                                return Err(syn::Error::new(
                                    option.path.span(),
                                    "unsupported federation_key option; expected fields or assume_unique",
                                ));
                            }
                            Ok(())
                        })?;
                    }
                    metadata.federation_keys.push(key);
                } else if meta.path.is_ident("unique_composite") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    let cols = lit
                        .value()
                        .split(',')
                        .map(|c| c.trim().to_string())
                        .filter(|c| !c.is_empty())
                        .collect::<Vec<_>>();
                    if cols.len() < 2 {
                        return Err(syn::Error::new(
                            lit.span(),
                            "unique_composite must include at least two comma-separated columns",
                        ));
                    }
                    metadata.unique_composite.push(cols);
                } else if meta.path.is_ident("index") || meta.path.is_ident("unique_index") {
                    let unique = meta.path.is_ident("unique_index");
                    let mut index = OrdinaryIndexMetadata {
                        unique,
                        ..OrdinaryIndexMetadata::default()
                    };
                    if meta.input.peek(syn::Token![=]) {
                        let value = meta.value()?;
                        let lit: syn::LitStr = value.parse()?;
                        index.columns = lit
                            .value()
                            .split(',')
                            .map(|c| c.trim().to_string())
                            .filter(|c| !c.is_empty())
                            .collect();
                    } else {
                        meta.parse_nested_meta(|option| {
                            if option.path.is_ident("name") {
                                let value = option.value()?;
                                let lit: syn::LitStr = value.parse()?;
                                index.name = Some(lit.value());
                            } else if option.path.is_ident("columns") {
                                let value = option.value()?;
                                index.columns = parse_string_array_expr(
                                    value,
                                    "index columns must be an array of field names",
                                )?;
                            } else if option.path.is_ident("directions") {
                                let value = option.value()?;
                                let directions = parse_string_array_expr(
                                    value,
                                    "index directions must be an array containing asc or desc",
                                )?;
                                index.directions = directions
                                    .into_iter()
                                    .map(|direction| {
                                        match direction.to_ascii_lowercase().as_str() {
                                            "asc" => Ok(OrdinaryIndexDirection::Asc),
                                            "desc" => Ok(OrdinaryIndexDirection::Desc),
                                            _ => Err(syn::Error::new(
                                                option.path.span(),
                                                "index directions must contain only asc or desc",
                                            )),
                                        }
                                    })
                                    .collect::<syn::Result<Vec<_>>>()?;
                            } else {
                                return Err(syn::Error::new(
                                    option.path.span(),
                                    "unsupported ordinary index option",
                                ));
                            }
                            Ok(())
                        })?;
                    }
                    if index.columns.is_empty() {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "index must include at least one column",
                        ));
                    }
                    if index
                        .name
                        .as_deref()
                        .is_some_and(|name| name.trim().is_empty())
                    {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "index name must not be empty",
                        ));
                    }
                    if !index.directions.is_empty() && index.directions.len() != index.columns.len()
                    {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "index directions must have the same arity as index columns",
                        ));
                    }
                    metadata.indexes.push(index);
                } else {
                    return Err(meta.error(format!("unsupported {attribute_name} option")));
                }
                Ok(())
            })?;
        } else if attr.path().is_ident("index") || attr.path().is_ident("unique_index") {
            let name = attr
                .path()
                .get_ident()
                .map(ToString::to_string)
                .unwrap_or_default();
            return Err(syn::Error::new_spanned(
                attr,
                format!(
                    "standalone #[{name}] is not supported; declare {name}(...) inside #[graphql_entity(...)] or #[repository_entity(...)]"
                ),
            ));
        } else if attr.path().is_ident("graphql_rls") {
            if metadata.rls.is_some() {
                return Err(syn::Error::new(
                    attr.span(),
                    "graphql_rls may only be declared once per entity",
                ));
            }
            metadata.rls = Some(parse_rls_metadata(attr)?);
        } else if attr.path().is_ident("graphql_orm") {
            let mut saw_option = false;
            attr.parse_nested_meta(|meta| {
                saw_option = true;
                if meta.path.is_ident("compose_complex_object") {
                    metadata.compose_complex_object = true;
                } else if meta.path.is_ident("object_fields") {
                    metadata.object_fields = Some(meta.path.span());
                } else if meta.path.is_ident("search") {
                    let mut search = SearchEntityMetadata {
                        span: meta.path.span(),
                        ..SearchEntityMetadata::default()
                    };
                    meta.parse_nested_meta(|search_meta| {
                        if search_meta.path.is_ident("index") {
                            let value = search_meta.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            search.index = lit.value;
                        } else if search_meta.path.is_ident("language") {
                            let value = search_meta.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            let language = lit.value();
                            if !valid_search_language(&language) {
                                return Err(syn::Error::new(
                                    lit.span(),
                                    "search language must be a non-empty lowercase ASCII identifier (a-z, 0-9, _, max 63 characters)",
                                ));
                            }
                            search.language = language;
                        } else if search_meta.path.is_ident("tokenizer") {
                            let value = search_meta.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            search.tokenizer = lit.value();
                        } else if search_meta.path.is_ident("min_token_len") {
                            let value = search_meta.value()?;
                            let lit: syn::LitInt = value.parse()?;
                            search.min_token_len = lit.base10_parse()?;
                        } else if search_meta.path.is_ident("fallback") {
                            let value = search_meta.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            match lit.value().as_str() {
                                "enabled" => search.fallback_enabled = true,
                                "disabled" => search.fallback_enabled = false,
                                _ => {
                                    return Err(syn::Error::new(
                                        lit.span(),
                                        "search fallback must be \"enabled\" or \"disabled\"",
                                    ));
                                }
                            }
                        } else {
                            return Err(syn::Error::new(
                                search_meta.path.span(),
                                "unsupported search option; expected index, language, tokenizer, min_token_len, or fallback",
                            ));
                        }
                        Ok(())
                    })?;
                    metadata.search = Some(search);
                } else if meta.path.is_ident("order_expression") {
                    let mut name = None;
                    let mut expression = None;
                    let mut parameter_provider = None;
                    meta.parse_nested_meta(|option| {
                        if option.path.is_ident("name") {
                            let value = option.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            validate_graphql_order_name(&lit.value(), lit.span())?;
                            name = Some(lit);
                        } else if option.path.is_ident("expression") {
                            let value = option.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            validate_order_expression(&lit.value(), lit.span())?;
                            expression = Some(lit.value());
                        } else if option.path.is_ident("parameters") {
                            let value = option.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            parameter_provider = Some(syn::parse_str::<syn::Path>(&lit.value()).map_err(
                                |_| {
                                    syn::Error::new(
                                        lit.span(),
                                        "order_expression parameters must be a Rust function path",
                                    )
                                },
                            )?);
                        } else {
                            return Err(syn::Error::new(
                                option.path.span(),
                                "unsupported order_expression option; expected name, expression, or parameters",
                            ));
                        }
                        Ok(())
                    })?;
                    let name = name.ok_or_else(|| {
                            syn::Error::new(
                                meta.path.span(),
                                "order_expression requires name = \"GraphQLField\"",
                            )
                        })?;
                    let expression = expression.ok_or_else(|| {
                            syn::Error::new(
                                meta.path.span(),
                                "order_expression requires expression = \"trusted SQL expression\"",
                            )
                        })?;
                    let (expression, parameter_names) =
                        rewrite_named_order_parameters(&expression, meta.path.span())?;
                    if !parameter_names.is_empty() && parameter_provider.is_none() {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "order_expression named parameters require parameters = \"server_function_path\"",
                        ));
                    }
                    if parameter_names.is_empty() && parameter_provider.is_some() {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "order_expression parameters requires at least one :named_parameter in expression",
                        ));
                    }
                    metadata.order_expressions.push(OrderExpressionMetadata {
                        name: name.value(),
                        name_span: name.span(),
                        expression,
                        parameter_provider,
                        parameter_names,
                    });
                } else if meta.path.is_ident("derived_scalar") {
                    metadata
                        .derived_scalars
                        .push(crate::derived_scalar::parse_derived_scalar_meta(&meta)?);
                } else if meta.path.is_ident("conditional_index") {
                    let mut index = ConditionalIndexMetadata::default();
                    meta.parse_nested_meta(|option| {
                        if option.path.is_ident("name") {
                            let value = option.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            index.name = Some(lit.value());
                        } else if option.path.is_ident("columns") {
                            let value = option.value()?;
                            index.columns = parse_string_array_expr(
                                value,
                                "conditional_index columns must be an array of field names",
                            )?;
                        } else if option.path.is_ident("unique") {
                            let value = option.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            index.unique = lit.value;
                        } else if option.path.is_ident("predicate_field") {
                            let value = option.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            index.predicate_field = Some(lit.value());
                        } else if option.path.is_ident("predicate_not_null") {
                            let value: syn::LitBool = option.value()?.parse()?;
                            index.predicate_not_null = value.value;
                        } else if option.path.is_ident("predicate_values") {
                            let value = option.value()?;
                            index.predicate_values = parse_string_array_expr(
                                value,
                                "conditional_index predicate_values must be an array of string literals",
                            )?;
                        } else {
                            return Err(syn::Error::new(
                                option.path.span(),
                                "unsupported conditional_index option",
                            ));
                        }
                        Ok(())
                    })?;
                    if index.columns.is_empty()
                        || index.predicate_field.is_none()
                        || index.predicate_not_null != index.predicate_values.is_empty()
                    {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "conditional_index requires columns, predicate_field, and either predicate_values or predicate_not_null = true",
                        ));
                    }
                    metadata.conditional_indexes.push(index);
                } else if meta.path.is_ident("projection") {
                    let mut projection = ProjectionMetadata {
                        private: true,
                        ..ProjectionMetadata::default()
                    };
                    meta.parse_nested_meta(|option| {
                        if option.path.is_ident("name") {
                            let value = option.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            projection.name = Some(lit);
                        } else if option.path.is_ident("fields") {
                            let value = option.value()?;
                            projection.fields = parse_projection_field_array(
                                value,
                            )?;
                        } else if option.path.is_ident("private") {
                            let value = option.value()?;
                            let lit: syn::LitBool = value.parse()?;
                            projection.private = lit.value;
                        } else {
                            return Err(syn::Error::new(
                                option.path.span(),
                                "unsupported projection option; expected name, fields, or private",
                            ));
                        }
                        Ok(())
                    })?;
                    if projection.name.is_none() {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "projection requires name = \"TypeName\"",
                        ));
                    }
                    if projection.fields.is_empty() {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "projection requires at least one field",
                        ));
                    }
                    if !projection.private {
                        return Err(syn::Error::new(
                            meta.path.span(),
                            "public GraphQL projections are not supported; use private = true",
                        ));
                    }
                    metadata.projections.push(projection);
                } else if meta.path.is_ident("operation_authorization") {
                    // `GraphQLOperations` owns this declaration. Consume its
                    // expression-valued options here so deriving
                    // `GraphQLEntity` alongside it remains order-independent.
                    meta.parse_nested_meta(|option| {
                        let value = option.value()?;
                        let _: syn::Expr = value.parse()?;
                        Ok(())
                    })?;
                } else {
                    return Err(meta.error("unsupported entity graphql_orm option"));
                }
                Ok(())
            })?;
            if !saw_option {
                return Err(syn::Error::new_spanned(
                    attr,
                    "graphql_orm requires at least one entity option",
                ));
            }
        } else if attr.path().is_ident("graphql") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename_fields") {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    metadata.graphql_rename_fields = Some(lit.value());
                    Ok(())
                } else {
                    // Validate output options once the object owner is known.
                    skip_foreign_option(&meta)
                }
            })?;
        } else if attr.path().is_ident("serde") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename_all") && meta.input.peek(syn::Token![=]) {
                    let value = meta.value()?;
                    let lit: syn::LitStr = value.parse()?;
                    metadata.serde_rename_all = Some(lit.value());
                    metadata.serde_rename_all_span = Some(lit.span());
                    Ok(())
                } else if meta.path.is_ident("rename_all") && meta.input.peek(syn::token::Paren) {
                    meta.parse_nested_meta(|inner| {
                        if inner.path.is_ident("serialize") && inner.input.peek(syn::Token![=]) {
                            let value = inner.value()?;
                            let lit: syn::LitStr = value.parse()?;
                            metadata.serde_serialize_rename_all = Some(lit.value());
                            metadata.serde_serialize_rename_all_span = Some(lit.span());
                            Ok(())
                        } else if inner.path.is_ident("deserialize")
                            && inner.input.peek(syn::Token![=])
                        {
                            let value = inner.value()?;
                            let _lit: syn::LitStr = value.parse()?;
                            Ok(())
                        } else {
                            metadata
                                .serde_unsupported_rename_all
                                .get_or_insert(inner.path.span());
                            skip_foreign_option(&inner)
                        }
                    })
                } else {
                    skip_foreign_option(&meta)
                }
            })?;
        }
    }

    if metadata.append_only && metadata.upsert.is_some() {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "append_only entities cannot declare upsert",
        ));
    }
    if metadata.retention_policy.is_some() && !metadata.append_only {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "retention_purge is valid only for append_only entities",
        ));
    }
    if metadata.policy_open && (metadata.read_policy.is_some() || metadata.write_policy.is_some()) {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "policy = \"open\" states that the entity declares no policy; remove it or remove read_policy and write_policy",
        ));
    }
    if metadata.append_only
        && metadata
            .rls
            .as_ref()
            .is_some_and(|rls| rls.update.is_some() || rls.delete.is_some())
    {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "append_only entities cannot declare UPDATE or DELETE RLS policies",
        ));
    }

    Ok(metadata)
}

/// PostgreSQL's identifier limit in bytes. Longer names are truncated by the
/// server, so generated names that would exceed it are shortened here.
const MAX_GENERATED_IDENTIFIER_BYTES: usize = 63;

/// Fixed GraphQL name under which a managed record version is also served;
/// mirrors `graphql_orm::graphql::orm::RECORD_VERSION_FIELD`.
pub(super) const RECORD_VERSION_FIELD: &str = "RecordVersion";

/// Bounds a generated physical identifier to 63 bytes.
///
/// Names that already fit are returned unchanged. Longer names keep a 46-byte
/// prefix (on a character boundary) followed by `_` and the 16-digit FNV-1a
/// hash of the complete name, matching the runtime's generated index,
/// foreign-key and check-constraint names. The result is deterministic, so
/// metadata, DDL and introspection agree on every backend.
pub(super) fn sanitize_generated_identifier_part(raw: &str, fallback: &str) -> String {
    let mut sanitized = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            sanitized.push(ch);
        } else if !sanitized.ends_with('_') {
            sanitized.push('_');
        }
    }
    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn bounded_generated_identifier(full: String) -> String {
    if full.len() <= MAX_GENERATED_IDENTIFIER_BYTES {
        return full;
    }
    let mut hash = 0xcbf29ce484222325u64;
    for byte in full.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let mut prefix_len = MAX_GENERATED_IDENTIFIER_BYTES - 17;
    while !full.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }
    format!("{}_{hash:016x}", &full[..prefix_len])
}

pub(super) fn validate_graphql_order_name(value: &str, span: proc_macro2::Span) -> syn::Result<()> {
    let mut chars = value.chars();
    let valid_start = chars
        .next()
        .is_some_and(|character| character == '_' || character.is_ascii_alphabetic());
    if !valid_start
        || !chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
        || value.starts_with("__")
    {
        return Err(syn::Error::new(
            span,
            "order_expression name must be a non-reserved GraphQL name",
        ));
    }
    Ok(())
}

pub(super) fn validate_order_expression(value: &str, span: proc_macro2::Span) -> syn::Result<()> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > 4096
        || value.chars().any(char::is_control)
        || value.contains(';')
        || value.contains("--")
        || value.contains("/*")
        || value.contains("*/")
    {
        return Err(syn::Error::new(
            span,
            "order_expression must be one trimmed, non-empty SQL expression without comments, statement separators, or control characters",
        ));
    }
    Ok(())
}

pub(super) fn rewrite_named_order_parameters(
    value: &str,
    span: proc_macro2::Span,
) -> syn::Result<(String, Vec<String>)> {
    let chars = value.chars().collect::<Vec<_>>();
    let mut output = String::with_capacity(value.len());
    let mut names = Vec::new();
    let mut index = 0usize;
    let mut quote = None;
    while index < chars.len() {
        let character = chars[index];
        if let Some(terminator) = quote {
            output.push(character);
            if character == terminator {
                if index + 1 < chars.len() && chars[index + 1] == terminator {
                    output.push(chars[index + 1]);
                    index += 2;
                    continue;
                }
                quote = None;
            }
            index += 1;
            continue;
        }
        if matches!(character, '\'' | '"') {
            quote = Some(character);
            output.push(character);
            index += 1;
            continue;
        }
        if character == '[' {
            quote = Some(']');
            output.push(character);
            index += 1;
            continue;
        }
        if matches!(character, '?' | '$' | '@') {
            return Err(syn::Error::new(
                span,
                "order_expression bind placeholders must use :name and a server parameter provider",
            ));
        }
        if character == ':' {
            if index + 1 < chars.len() && chars[index + 1] == ':' {
                output.push(':');
                output.push(':');
                index += 2;
                continue;
            }
            if index + 1 < chars.len()
                && (chars[index + 1] == '_' || chars[index + 1].is_ascii_alphabetic())
            {
                let start = index + 1;
                let mut end = start + 1;
                while end < chars.len() && (chars[end] == '_' || chars[end].is_ascii_alphanumeric())
                {
                    end += 1;
                }
                names.push(chars[start..end].iter().collect());
                output.push('?');
                index = end;
                continue;
            }
        }
        output.push(character);
        index += 1;
    }
    Ok((output, names))
}

pub(crate) fn has_repository_entity_attribute(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|attribute| attribute.path().is_ident("repository_entity"))
}

pub(crate) fn has_graphql_entity_attribute(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|attribute| attribute.path().is_ident("graphql_entity"))
}

pub(super) fn parse_string_array_expr(
    input: ParseStream<'_>,
    message: &str,
) -> syn::Result<Vec<String>> {
    let expr: syn::Expr = input.parse()?;
    match expr {
        syn::Expr::Array(array) => array
            .elems
            .into_iter()
            .map(|expr| match expr {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(lit),
                    ..
                }) => Ok(lit.value()),
                other => Err(syn::Error::new_spanned(other, message)),
            })
            .collect(),
        other => Err(syn::Error::new_spanned(other, message)),
    }
}

fn parse_type_path_array_expr(
    input: ParseStream<'_>,
    message: &str,
) -> syn::Result<Vec<(syn::Path, proc_macro2::Span)>> {
    let expr: syn::Expr = input.parse()?;
    match expr {
        syn::Expr::Array(array) => array
            .elems
            .into_iter()
            .map(|expr| match expr {
                syn::Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(lit),
                    ..
                }) => {
                    let path: syn::Path = lit
                        .parse()
                        .map_err(|_| syn::Error::new(lit.span(), message))?;
                    Ok((path, lit.span()))
                }
                syn::Expr::Path(expr_path) if expr_path.qself.is_none() => {
                    let span = expr_path.span();
                    Ok((expr_path.path, span))
                }
                other => Err(syn::Error::new_spanned(other, message)),
            })
            .collect(),
        other => Err(syn::Error::new_spanned(other, message)),
    }
}

fn parse_projection_field_array(input: ParseStream<'_>) -> syn::Result<Vec<String>> {
    let expr: syn::Expr = input.parse()?;
    let syn::Expr::Array(array) = expr else {
        return Err(syn::Error::new_spanned(
            expr,
            "projection fields must be an array of Rust field identifiers",
        ));
    };
    array
        .elems
        .into_iter()
        .map(|expr| match expr {
            syn::Expr::Path(path) if path.path.segments.len() == 1 => {
                Ok(path.path.segments[0].ident.to_string())
            }
            other => Err(syn::Error::new_spanned(
                other,
                "projection fields must contain Rust field identifiers, not strings or paths",
            )),
        })
        .collect()
}

pub(crate) fn validate_backend_search_declarations(
    backend: crate::backend::BackendKind,
    entity_meta: &EntityMetadata,
    parsed_fields: &[super::metadata::ParsedField],
) -> syn::Result<()> {
    if backend != crate::backend::BackendKind::Mssql {
        return Ok(());
    }
    if let Some(search) = &entity_meta.search {
        return Err(syn::Error::new(
            search.span,
            "full-text search (`#[graphql_orm(search(...))]`) is not supported for backend = \"mssql\"; supported backends are \"sqlite\" and \"postgres\"",
        ));
    }
    if entity_meta
        .query_shapes
        .as_ref()
        .is_some_and(|shapes| shapes.iter().any(|shape| shape == "search"))
    {
        return Err(syn::Error::new(
            entity_meta
                .query_shapes_span
                .unwrap_or_else(proc_macro2::Span::call_site),
            "query_shapes = \"...search...\" is not supported for backend = \"mssql\"; full-text search is supported only for \"sqlite\" and \"postgres\"",
        ));
    }
    for parsed in parsed_fields {
        if let Some(search) = &parsed.meta.search {
            return Err(syn::Error::new(
                search.span,
                "full-text search (`#[graphql_orm(searchable(...))]`) is not supported for backend = \"mssql\"; supported backends are \"sqlite\" and \"postgres\"",
            ));
        }
        if let Some(search_json) = parsed.meta.search_json.first() {
            return Err(syn::Error::new(
                search_json.span,
                "full-text search (`#[graphql_orm(search_json(...))]`) is not supported for backend = \"mssql\"; supported backends are \"sqlite\" and \"postgres\"",
            ));
        }
        if let Some(search_relation) = &parsed.meta.search_relation {
            return Err(syn::Error::new(
                search_relation.span,
                "full-text search (`#[graphql_orm(search_relation(...))]`) is not supported for backend = \"mssql\"; supported backends are \"sqlite\" and \"postgres\"",
            ));
        }
        if parsed.meta.allow_search_document {
            return Err(syn::Error::new(
                parsed
                    .meta
                    .allow_search_document_span
                    .unwrap_or_else(|| parsed.field.span()),
                "full-text search (`#[graphql_orm(allow_search_document)]`) is not supported for backend = \"mssql\"; supported backends are \"sqlite\" and \"postgres\"",
            ));
        }
    }
    Ok(())
}

fn valid_search_language(language: &str) -> bool {
    !language.is_empty()
        && language.len() <= 63
        && language.starts_with(|c: char| c.is_ascii_lowercase())
        && language
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}
