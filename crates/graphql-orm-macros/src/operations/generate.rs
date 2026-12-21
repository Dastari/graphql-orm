use super::append_and_composite::{
    AppendOnlySurfaceInput, CompositeMutationSurfaceInput, composite_requote_set_clauses,
    emit_append_only_surface, emit_composite_mutation_surface,
};
use super::authorization::{
    FixedOperationAuthorization, ScopeTemplateArgumentSpec,
    parse_operation_authorizations_with_spans, scope_enforcement_tokens, write_scope_tokens,
};
use super::metadata::{
    MetadataAndFederationInput, emit_generated_write_config,
    emit_operation_metadata_and_federation, generated_resolver_schema_signature,
};
use super::mutations;
use super::nested_create;
use super::primary_key::{
    KeyTypeAndSingleQueryArgs, collect_primary_key_fields, emit_key_condition_method,
    emit_key_type_and_single_query_args, parse_keyset_parts, semantic_argument_description,
};
use super::queries;
use super::repository_extensions::{
    SetDeleteAndBoundedEmission, emit_cas_surface, emit_managed_version_helper_methods,
    emit_retention_surface, emit_search_maintenance, emit_set_delete_and_bounded_surfaces,
};
use super::sql_binds::graphql_input_checks;
use super::standard_surface::{
    NonFullWriteSurfaceInput, StandardMutationObjectsEmission, StandardMutationObjectsInput,
    StandardWriteSurfaceInput, emit_non_full_write_surface, emit_standard_mutation_objects,
    emit_standard_write_surface,
};
use super::subscriptions::{
    ChangedFrameEmission, ChangedFrameInput, PropagationAndReadonlyChangedInput,
    SubscriptionPropagationEmission, SubscriptionPropagationInput, SubscriptionSurfaceInput,
    collect_propagated_relations, emit_changed_frame_and_replay,
    emit_generated_subscription_surface, emit_propagation_and_readonly_changed,
    emit_subscription_propagation_helpers,
};
use super::upsert::{
    UpsertHelpersEmission, UpsertRepositoryInput, emit_upsert_helpers,
    emit_upsert_repository_and_trait, resolve_upsert_bound_keys, resolve_upsert_config,
};
use super::validation::{
    MutationShapesValidationInput, PublicMutationAvailability, TransientInputs,
    build_transient_inputs, validate_entity_write_modes, validate_mutation_shapes_and_policies,
    validate_operation_disable_flags, validate_repository_mutations_fields,
};
use super::write_fields::{WriteFieldsInput, WriteFieldsPlan, build_write_fields_plan};
use crate::backend::{
    BackendKind, backend_delimit_identifier_path, backend_marker_tokens, backend_pool_type_tokens,
    backend_render_identifier_path, backend_select_column_sql, resolve_backend,
};
use crate::entity::{
    is_byte_vec_type, is_uuid_type, parse_entity_metadata, parse_field_metadata,
    resolver_auth_mode_tokens,
};
use crate::naming::{
    apply_graphql_case, selected_argument_case, selected_field_case, selected_field_case_rule,
    selected_resolver_case,
};
use quote::quote;
use syn::{Data, DeriveInput, Fields};

pub(crate) fn generate_graphql_operations(
    input: &DeriveInput,
) -> syn::Result<proc_macro2::TokenStream> {
    let mut generated: syn::File = syn::parse2(generate_graphql_operations_unfiltered(input)?)?;
    // Before dependent-delete and shape filtering remove resolvers, so every
    // runtime-filtered catalogue entry is still described by its resolver.
    crate::catalog_arguments::fill(&mut generated, &input.ident)?;
    let metadata = parse_entity_metadata(&input.attrs)?;
    if !metadata.dependent_deletes
        && metadata.query_shapes.is_none()
        && metadata.mutation_shapes.is_none()
    {
        return Ok(quote! { #generated });
    }
    // Object's skipped methods retain ordinary Rust signatures. Removing a
    // disabled method also removes its GraphQL-only parameter attributes.
    let queries_name = format!("{}Queries", input.ident);
    let mutations_name = format!("{}Mutations", input.ident);
    for item in &mut generated.items {
        let syn::Item::Impl(implementation) = item else {
            continue;
        };
        let syn::Type::Path(target) = implementation.self_ty.as_ref() else {
            continue;
        };
        let Some(target) = target
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
        else {
            continue;
        };
        if let (Some(shapes), true) = (&metadata.query_shapes, target == queries_name) {
            implementation.items.retain(|item| {
                let syn::ImplItem::Fn(method) = item else {
                    return true;
                };
                let shape = match method.sig.ident.to_string().as_str() {
                    "get_by_id" => "single",
                    "list" => "list",
                    "keyset" => "keyset",
                    "authorized_scan" => "scan",
                    "search" => "search",
                    "aggregate" => "aggregate",
                    _ => return true,
                };
                shapes.iter().any(|selected| selected == shape)
            });
        }
        if let (Some(shapes), true) = (&metadata.mutation_shapes, target == mutations_name) {
            // The generated object method names are the selector names, so a
            // selector and its resolver cannot drift apart.
            implementation.items.retain(|item| {
                let syn::ImplItem::Fn(method) = item else {
                    return true;
                };
                let name = method.sig.ident.to_string();
                if !matches!(
                    name.as_str(),
                    "create" | "upsert" | "update" | "update_many" | "delete" | "delete_many"
                ) {
                    return true;
                }
                shapes.contains(&name)
            });
        }
        if metadata.dependent_deletes && target == mutations_name {
            // The old bulk route must not bypass dependent authorization or limits.
            implementation.items.retain(|item| {
                !matches!(item, syn::ImplItem::Fn(method) if method.sig.ident == "delete_many")
            });
        }
    }
    Ok(quote! { #generated })
}

fn generate_graphql_operations_unfiltered(
    input: &DeriveInput,
) -> syn::Result<proc_macro2::TokenStream> {
    let struct_name = &input.ident;
    let struct_name_str = struct_name.to_string();
    let entity_meta = parse_entity_metadata(&input.attrs)?;
    let (operation_authorizations, operation_authorization_spans) =
        parse_operation_authorizations_with_spans(&input.attrs)?;
    let (queries_disabled, mutations_disabled, subscriptions_disabled, changed_replay) =
        validate_operation_disable_flags(input, &entity_meta, &operation_authorizations)?;
    let query_shape_enabled = |shape: &str| {
        entity_meta
            .query_shapes
            .as_ref()
            .is_none_or(|shapes| shapes.iter().any(|selected| selected == shape))
    };
    let query_shape_skip = |shape: &str| {
        if query_shape_enabled(shape) {
            quote! {}
        } else {
            quote! { skip, }
        }
    };
    let single_query_skip = query_shape_skip("single");
    let list_query_skip = query_shape_skip("list");
    let keyset_query_skip = query_shape_skip("keyset");
    let scan_query_skip = query_shape_skip("scan");
    let search_query_skip = query_shape_skip("search");
    let aggregate_query_skip = query_shape_skip("aggregate");
    let resolver_auth_mode =
        resolver_auth_mode_tokens(entity_meta.auth.as_deref(), struct_name.span())?;
    let authenticated_directive = match entity_meta.auth.as_deref() {
        Some("required") => quote! {
            directive = ::graphql_orm::graphql::federation::federation_authenticated::apply(),
        },
        _ => quote! {},
    };
    let backend = resolve_backend(
        entity_meta.backend.as_ref(),
        struct_name.span(),
        "graphql_entity",
    )?;
    if entity_meta.external_create_receipt && backend != BackendKind::Mssql {
        return Err(syn::Error::new(
            struct_name.span(),
            "external_create_receipt requires SQL Server",
        ));
    }
    let prepare_create = entity_meta
        .transient_input
        .as_ref()
        .and_then(|arg| arg.prepare_create.as_ref().map(|path| (path, arg.required)));
    if let Some((path, _)) = prepare_create
        && backend != BackendKind::Sqlite
    {
        return Err(syn::Error::new_spanned(
            path,
            "prepare_create requires SQLite",
        ));
    }
    let schema_policy_read_only = matches!(
        entity_meta.schema_policy.as_deref(),
        Some("external_read_only")
    );
    let backend_writable = backend != BackendKind::Mssql
        || entity_meta.schema_policy.as_deref() == Some("external_writable");
    let backend_marker = backend_marker_tokens(backend);
    let rls_request_guard = quote! {
        ::graphql_orm::graphql::orm::__ensure_entity_rls_request_context::<#struct_name, #backend_marker>(
            ctx,
            <#struct_name as ::graphql_orm::graphql::orm::Entity>::entity_name(),
        )?;
    };
    let pool_type = backend_pool_type_tokens(backend);

    let undeclared_operation_authorization = match entity_meta.auth.as_deref() {
        Some("required") => quote! {
            ::graphql_orm::graphql::orm::GraphqlAuthorizationRequirement::Authenticated
        },
        Some("none") => quote! {
            ::graphql_orm::graphql::orm::GraphqlAuthorizationRequirement::Public
        },
        Some("optional") => quote! {
            ::graphql_orm::graphql::orm::GraphqlAuthorizationRequirement::SubgraphOnly {
                policy: ::graphql_orm::graphql::orm::GraphqlUnrepresentablePolicy::new(
                    ::graphql_orm::graphql::orm::GraphqlUnrepresentablePolicyCode::Unsupported,
                    "entity auth is optional",
                ),
            }
        },
        None => quote! {
            ::graphql_orm::graphql::orm::GraphqlAuthorizationRequirement::SubgraphOnly {
                policy: ::graphql_orm::graphql::orm::GraphqlUnrepresentablePolicy::new(
                    ::graphql_orm::graphql::orm::GraphqlUnrepresentablePolicyCode::Unsupported,
                    "entity auth is not declared",
                ),
            }
        },
        Some(_) => {
            unreachable!("entity auth is validated before authorization metadata is emitted")
        }
    };
    let authorization_tokens = |category: &str| {
        operation_authorizations.get(category).map_or_else(
            || undeclared_operation_authorization.clone(),
            FixedOperationAuthorization::requirement_tokens,
        )
    };
    let requires_scopes_tokens = |category: &str| {
        operation_authorizations.get(category).map_or_else(
            || quote! {},
            FixedOperationAuthorization::requires_scopes_tokens,
        )
    };
    let list_operation_authorization = authorization_tokens("list");
    let list_requires_scopes = requires_scopes_tokens("list");
    let aggregate_operation_authorization = authorization_tokens("aggregate");
    let aggregate_requires_scopes = requires_scopes_tokens("aggregate");
    let search_operation_authorization = authorization_tokens("search");
    let search_requires_scopes = requires_scopes_tokens("search");
    let keyset_list_operation_authorization = authorization_tokens("keyset_list");
    let keyset_list_requires_scopes = requires_scopes_tokens("keyset_list");
    let single_read_operation_authorization = authorization_tokens("single_read");
    let single_read_requires_scopes = requires_scopes_tokens("single_read");
    let create_operation_authorization = authorization_tokens("create");
    let create_requires_scopes = requires_scopes_tokens("create");
    let upsert_operation_authorization = authorization_tokens("upsert");
    let upsert_requires_scopes = requires_scopes_tokens("upsert");
    let update_operation_authorization = authorization_tokens("update");
    let update_requires_scopes = requires_scopes_tokens("update");
    let update_many_operation_authorization = authorization_tokens("update_many");
    let update_many_requires_scopes = requires_scopes_tokens("update_many");
    let delete_operation_authorization = authorization_tokens("delete");
    let delete_requires_scopes = requires_scopes_tokens("delete");
    let delete_many_operation_authorization = authorization_tokens("delete_many");
    let delete_many_requires_scopes = requires_scopes_tokens("delete_many");
    let subscription_operation_authorization = authorization_tokens("subscription");
    let subscription_requires_scopes = operation_authorizations.get("subscription").map_or_else(
        || quote! {},
        FixedOperationAuthorization::federation_requires_scopes_directive_tokens,
    );

    let data = match &input.data {
        Data::Struct(data) => data,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "GraphQLOperations can only be derived for structs",
            ));
        }
    };

    let fields = match &data.fields {
        Fields::Named(fields) => &fields.named,
        _ => {
            return Err(syn::Error::new_spanned(
                input,
                "GraphQLOperations requires named fields",
            ));
        }
    };
    crate::entity::validate_host_timestamp_fields(fields, !entity_meta.schema_only)?;
    let parsed_fields = fields
        .iter()
        .map(|field| {
            Ok(crate::entity::ParsedField {
                field: field.clone(),
                meta: parse_field_metadata(field)?,
            })
        })
        .collect::<syn::Result<Vec<_>>>()?;
    crate::entity::validate_backend_search_declarations(backend, &entity_meta, &parsed_fields)?;
    crate::entity::validate_mssql_identity_fields(
        backend,
        &entity_meta,
        entity_meta.schema_only,
        &parsed_fields,
    )?;
    if backend == BackendKind::Mssql
        && let Some(&span) = operation_authorization_spans.get("search")
    {
        return Err(syn::Error::new(
            span,
            "operation authorization category `search` is not supported for backend = \"mssql\"; full-text search is supported only for \"sqlite\" and \"postgres\"",
        ));
    }

    let graphql_rename_fields = entity_meta.graphql_rename_fields.as_deref();
    let serde_rename_all = entity_meta.serde_rename_all.as_deref();
    let table_name = entity_meta.table_name.as_deref().unwrap_or("unknown");
    crate::backend::validate_declared_identifier_path(
        backend,
        table_name,
        entity_meta.table_span.unwrap_or_else(|| struct_name.span()),
        "table",
    )?;
    // Generated DML names the table with the backend's rendered identifier;
    // `table_name` itself stays the raw identity used by hooks and descriptors.
    let sql_table_name = backend_render_identifier_path(backend, table_name);
    let plural_name = entity_meta
        .plural_name
        .as_ref()
        .map(syn::LitStr::value)
        .unwrap_or_else(|| format!("{}s", struct_name));

    // Generate optional post-mutation hook code if a hook path is configured.
    //
    // Expected signature:
    // `async fn(&::graphql_orm::async_graphql::Context<'_>, &#pool_type, &#Entity, ChangeAction)
    //      -> ::graphql_orm::async_graphql::Result<()>`
    let notify_handler_path = if let Some(ref notify_handler) = entity_meta.notify_handler {
        Some(notify_handler.parse::<syn::Path>().map_err(|_| {
            syn::Error::new(
                notify_handler.span(),
                "graphql_entity notify/notify_with must be a valid Rust path string",
            )
        })?)
    } else {
        None
    };
    let notify_single = |action: proc_macro2::TokenStream| {
        if let Some(ref handler) = notify_handler_path {
            if entity_meta.notify_report_errors {
                quote! {
                    if let ::std::result::Result::Err(error) = #handler(ctx, pool, &entity, #action).await {
                        db.report_post_commit_error(error.message).await;
                    }
                }
            } else {
                quote! { #handler(ctx, pool, &entity, #action).await.map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?; }
            }
        } else {
            quote! {}
        }
    };
    let notify_on_updated =
        notify_single(quote! { ::graphql_orm::graphql::orm::ChangeAction::Updated });
    let notify_on_deleted =
        notify_single(quote! { ::graphql_orm::graphql::orm::ChangeAction::Deleted });
    let notify_single_resolver = |action: proc_macro2::TokenStream| {
        if let Some(ref handler) = notify_handler_path {
            if entity_meta.notify_report_errors {
                quote! {
                    if let ::std::result::Result::Err(error) = #handler(ctx, pool, &entity, #action).await {
                        db.report_post_commit_error(error.message).await;
                    }
                }
            } else {
                quote! {
                    if let ::std::result::Result::Err(error) = #handler(ctx, pool, &entity, #action).await {
                        return __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(
                            ctx,
                            ::std::result::Result::Err(::graphql_orm::graphql::errors::graphql_error_from_callback(error)),
                        );
                    }
                }
            }
        } else {
            quote! {}
        }
    };
    let notify_on_created_resolver =
        notify_single_resolver(quote! { ::graphql_orm::graphql::orm::ChangeAction::Created });
    let notify_on_updated_resolver =
        notify_single_resolver(quote! { ::graphql_orm::graphql::orm::ChangeAction::Updated });
    let notify_on_deleted_resolver =
        notify_single_resolver(quote! { ::graphql_orm::graphql::orm::ChangeAction::Deleted });
    let has_notify_handler = notify_handler_path.is_some();
    // `mutation_error_codes`: a single-row result's `ErrorCode` beside `Error`,
    // and a code for the bulk filter refusals. Without it the result types
    // keep their shape and the bulk codes stay null.
    let error_code_field = if entity_meta.mutation_error_codes {
        quote! {
            /// Stable code of `error`, from the ORM's public error codes. Null on success.
            pub error_code: ::std::option::Option<::std::string::String>,
        }
    } else {
        quote! {}
    };
    let error_code_none = if entity_meta.mutation_error_codes {
        quote! { error_code: ::std::option::Option::None, }
    } else {
        quote! {}
    };
    // `create_acknowledge = true` (#1618): `replayed` beside `error`, true
    // only when a create hook acknowledged a replay without writing. Without
    // it the result type keeps its shape.
    let create_acknowledge = entity_meta.create_acknowledge.is_some();
    let result_error_code_field = if create_acknowledge {
        quote! {
            #error_code_field
            /// True when the create was acknowledged as a replay of an earlier
            /// create and wrote nothing; false for every write and refusal.
            pub replayed: bool,
        }
    } else {
        error_code_field
    };
    let result_error_code_none = if create_acknowledge {
        quote! { #error_code_none replayed: false, }
    } else {
        error_code_none.clone()
    };
    let create_result_fields = if create_acknowledge {
        quote! { #error_code_none replayed: __gom_replayed, }
    } else {
        result_error_code_none.clone()
    };
    let result_error_code_from_graphql = if entity_meta.mutation_error_codes {
        quote! {
            result.error_code = error.extensions.as_ref().and_then(|ext| ext.get("code")).and_then(|value| match value {
                ::graphql_orm::async_graphql::Value::String(code) => ::std::option::Option::Some(code.clone()),
                _ => ::std::option::Option::None,
            });
        }
    } else {
        quote! { let _ = &error.extensions; }
    };
    let refusal_error_code = if entity_meta.mutation_error_codes {
        quote! { result.error_code = ::std::option::Option::Some(code.as_str().to_owned()); }
    } else {
        quote! { let _ = code; }
    };
    let rejected_error_code = if entity_meta.mutation_error_codes {
        quote! { result.error_code = code; }
    } else {
        quote! { let _ = code; }
    };
    let result_error_code_get = if entity_meta.mutation_error_codes {
        quote! { self.error_code.clone() }
    } else {
        quote! { ::std::option::Option::None }
    };
    let notify_bulk = |action: proc_macro2::TokenStream| {
        if let Some(ref handler) = notify_handler_path {
            quote! {
                for entity in &notification_rows {
                    if let ::std::result::Result::Err(error) = #handler(ctx, db.pool(), entity, #action).await {
                        db.report_post_commit_error(error.message.clone()).await;
                        let safe_error = ::graphql_orm::graphql::errors::graphql_error_from_sqlx(
                            ::graphql_orm::graphql::errors::sqlx_error_from_graphql(error));
                        result.notification_errors.get_or_insert_with(::std::vec::Vec::new).push(
                            ::graphql_orm::graphql::orm::NotificationError::from_graphql_error(safe_error));
                    }
                }
            }
        } else {
            quote! {}
        }
    };
    let notify_bulk_updated =
        notify_bulk(quote! { ::graphql_orm::graphql::orm::ChangeAction::Updated });
    let notify_bulk_deleted =
        notify_bulk(quote! { ::graphql_orm::graphql::orm::ChangeAction::Deleted });
    let entity_name_lit = struct_name_str.clone();

    validate_repository_mutations_fields(struct_name, &entity_meta, fields)?;
    let primary_key_fields =
        collect_primary_key_fields(struct_name, fields, graphql_rename_fields, serde_rename_all)?;
    let has_composite_primary_key = primary_key_fields.len() > 1;
    // `mutation_shapes` opts a writable composite-key entity into generated
    // GraphQL create, update and delete (#1617). Without it the entity keeps
    // no generated GraphQL writes, as before.
    let composite_graphql_writes = has_composite_primary_key
        && !entity_meta.append_only
        && entity_meta.mutation_shapes.is_some()
        && backend_writable
        && !schema_policy_read_only;
    let composite_repository_mutations = validate_entity_write_modes(
        input,
        struct_name,
        &struct_name_str,
        &entity_meta,
        fields,
        &primary_key_fields,
        has_composite_primary_key,
        composite_graphql_writes,
        backend_writable,
        schema_policy_read_only,
    )?;
    let first_primary_key = primary_key_fields
        .first()
        // The primary-key collection always emits an explicit or fallback key.
        .expect("primary key collection includes fallback id");
    let pk_field = first_primary_key.field_name.clone();
    let pk_column = first_primary_key
        .meta
        .db_column
        .as_deref()
        .unwrap_or(&first_primary_key.rust_name);
    let pk_type_ty: syn::Type = first_primary_key.field_type.clone();
    let pk_type = quote! { #pk_type_ty };
    let nested_create = nested_create::Declaration::parse(
        fields,
        &entity_meta,
        backend,
        &pk_field,
        graphql_rename_fields,
        serde_rename_all,
    )?;
    let nested_parent = nested_create
        .has_relations()
        .then(|| nested_create.parent(&pk_field));
    let supports_nested_create = nested_parent.is_some() || !nested_create.keys.is_empty();
    // Composite keys written through generated creates are always host-supplied.
    let mssql_identity_pk = !has_composite_primary_key
        && first_primary_key
            .meta
            .auto_generated
            .is_some_and(crate::entity::AutoGeneratedMode::is_mssql_identity);
    let client_generated_pk = !(has_composite_primary_key
        && (entity_meta.append_only || composite_graphql_writes))
        && !mssql_identity_pk
        && first_primary_key
            .meta
            .auto_generated
            .map(crate::entity::AutoGeneratedMode::is_client_uuid)
            .unwrap_or_else(|| pk_field == syn::Ident::new("id", pk_field.span()));
    let auto_generated_pk = client_generated_pk || mssql_identity_pk;
    if composite_repository_mutations && auto_generated_pk {
        return Err(syn::Error::new_spanned(
            &first_primary_key.field_name,
            "repository mutation composite keys cannot contain an auto-generated primary field; set auto_generated = false",
        ));
    }
    let mut version_fields = Vec::new();
    for field in fields {
        let meta = parse_field_metadata(field)?;
        if meta.is_version {
            version_fields.push((field, meta));
        }
    }
    if version_fields.len() > 1 {
        return Err(syn::Error::new_spanned(
            struct_name,
            "only one #[graphql_orm(version)] field is allowed per entity",
        ));
    }
    let version_field = version_fields.first().map(|(field, meta)| {
        // The operations derive reaches this loop only for syn::Fields::Named.
        let ident = field.ident.clone().expect("named entity field");
        let rust_name = ident.to_string();
        let column = meta.db_column.clone().unwrap_or(rust_name);
        (ident, field.ty.clone(), column)
    });
    let managed_version_field = version_fields
        .first()
        .filter(|(_, meta)| meta.managed_version)
        .and_then(|_| version_field.clone());
    let expected_version_arg_name =
        apply_graphql_case("expected_version", selected_argument_case());
    let (expected_version_param, expected_version_binding) = if managed_version_field.is_some() {
        (
            quote! {
                #[graphql(
                    name = #expected_version_arg_name,
                    desc = "Apply only if the record's current managed version equals this value; otherwise fail with CONFLICT and write nothing"
                )]
                #[__gom_catalogue_type(Option<i64>)]
                expected_version: ::std::option::Option<i64>,
            },
            quote! { expected_version },
        )
    } else {
        (quote! {}, quote! { ::std::option::Option::None })
    };
    // `update_expected_version = "required"` makes only the update's argument
    // non-null (#851); `delete_expected_version = "required"` makes only the
    // delete's argument non-null (#1171).
    let (update_expected_version_param, update_expected_version_binding) = if managed_version_field
        .is_some()
        && entity_meta.update_expected_version_required.is_some()
    {
        (
            quote! {
                #[graphql(
                    name = #expected_version_arg_name,
                    desc = "Required. Apply only if the record's current managed version equals this value; otherwise fail with CONFLICT and write nothing"
                )]
                #[__gom_catalogue_type(i64)]
                expected_version: i64,
            },
            quote! { ::std::option::Option::Some(expected_version) },
        )
    } else {
        (
            expected_version_param.clone(),
            expected_version_binding.clone(),
        )
    };
    let (delete_expected_version_param, delete_expected_version_binding) = if managed_version_field
        .is_some()
        && entity_meta.delete_expected_version_required.is_some()
    {
        (
            quote! {
                #[graphql(
                    name = #expected_version_arg_name,
                    desc = "Required. Apply only if the record's current managed version equals this value; otherwise fail with CONFLICT and write nothing"
                )]
                #[__gom_catalogue_type(i64)]
                expected_version: i64,
            },
            quote! { ::std::option::Option::Some(expected_version) },
        )
    } else {
        (
            expected_version_param.clone(),
            expected_version_binding.clone(),
        )
    };
    let managed_version_column = managed_version_field
        .as_ref()
        .map(|(_, _, column)| column.as_str());
    let managed_version_column_option = match managed_version_column {
        Some(column) => quote! { ::std::option::Option::Some(#column) },
        None => quote! { ::std::option::Option::None },
    };
    let version_assignment_tokens = match managed_version_column {
        Some(column) => {
            let quoted = backend_delimit_identifier_path(backend, column);
            let assignment = format!("{quoted} = {quoted} + 1");
            quote! {
                set_clauses.push(::std::string::String::from(#assignment));
            }
        }
        None => quote! {},
    };
    let repository_version_assignment = version_assignment_tokens.clone();
    let graphql_version_assignment = version_assignment_tokens;
    let managed_version_helper_methods =
        emit_managed_version_helper_methods(backend, managed_version_field.as_ref());
    if let Some((_, ty, _)) = &version_field
        && !matches!(ty, syn::Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == "i64"))
    {
        return Err(syn::Error::new_spanned(
            ty,
            "#[graphql_orm(version)] currently requires an i64 field",
        ));
    }
    let parsed_for_derived = crate::entity::collect_parsed_fields(fields.iter())?;
    let derived_column_infos = crate::entity::build_derived_column_infos(
        &parsed_for_derived,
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
    let keyset_parts = parse_keyset_parts(
        struct_name,
        &entity_meta,
        fields,
        &resolved_derived_scalars,
        &primary_key_fields,
        has_composite_primary_key,
    )?;
    let upsert_config = resolve_upsert_config(
        struct_name,
        fields,
        &entity_meta,
        backend,
        auto_generated_pk,
    )?;
    let upsert_bound_keys =
        resolve_upsert_bound_keys(input, fields, &entity_meta, upsert_config.as_ref(), backend)?;
    let graphql_upsert_enabled = upsert_config.as_ref().is_some_and(|config| {
        config.fields.iter().all(|field| {
            field.graphql_create_visible
                || upsert_bound_keys
                    .iter()
                    .any(|key| key.field_name == field.field_name)
        })
    });
    let generates_standard_write_surface = backend_writable
        && !schema_policy_read_only
        && !has_composite_primary_key
        && !entity_meta.append_only;
    let pk_is_uuid = is_uuid_type(&pk_type_ty);
    let pk_is_bytes = is_byte_vec_type(&pk_type_ty);
    // Single-key write/readback paths use the same typed binder as key-based
    // repository reads. Display/event IDs below remain strings; SQL keys do not.
    let pk_bind_value = quote! {
        #struct_name::__gom_key_values(&id).remove(0)
    };
    let pk_bind_value_ref = quote! {
        #struct_name::__gom_key_values(id).remove(0)
    };
    let created_pk_value = quote! {
        #struct_name::__gom_key_values(&created_pk).remove(0)
    };
    let created_pk_id_string = if pk_is_bytes {
        quote! { ::graphql_orm::graphql::orm::binary_key_id(&created_pk) }
    } else {
        quote! { created_pk.to_string() }
    };
    let pk_id_for_entity = if pk_is_bytes {
        quote! { ::graphql_orm::graphql::orm::binary_key_id(&entity.#pk_field) }
    } else {
        quote! { entity.#pk_field.to_string() }
    };
    let pk_id_for_ref = if pk_is_bytes {
        quote! { ::graphql_orm::graphql::orm::binary_key_id(id) }
    } else {
        quote! { id.to_string() }
    };

    let propagated_relations = collect_propagated_relations(
        fields,
        &pk_field,
        backend,
        crate::entity::has_repository_entity_attribute(&input.attrs),
        graphql_rename_fields,
        serde_rename_all,
    )?;
    // Generate type names
    let queries_struct = quote::format_ident!("{}Queries", struct_name);
    let mutations_struct = quote::format_ident!("{}Mutations", struct_name);
    let subscriptions_struct = quote::format_ident!("{}Subscriptions", struct_name);
    let where_input = quote::format_ident!("{}WhereInput", struct_name);
    let aggregate_field = quote::format_ident!("{}AggregateField", struct_name);
    let aggregate_metric_input = quote::format_ident!("{}AggregateMetricInput", struct_name);
    let order_by_input = quote::format_ident!("{}OrderByInput", struct_name);
    let create_input = quote::format_ident!("Create{}Input", struct_name);
    let update_input = quote::format_ident!("Update{}Input", struct_name);
    let graphql_create_input = quote::format_ident!("GraphQLCreate{}Input", struct_name);
    let graphql_update_input = quote::format_ident!("GraphQLUpdate{}Input", struct_name);
    let result_type = quote::format_ident!("{}Result", struct_name);
    let create_result_type = if entity_meta.create_receipt.is_some() {
        quote::format_ident!("Create{}ReceiptResult", struct_name)
    } else {
        result_type.clone()
    };
    let changed_event = quote::format_ident!("{}ChangedEvent", struct_name);

    // GraphQL type names remain PascalCase; public fields follow crate naming features.
    let resolver_case = selected_resolver_case();
    let argument_case = selected_argument_case();
    let field_case = selected_field_case();
    let field_case_rule = selected_field_case_rule();
    let list_query_name = apply_graphql_case(&plural_name, resolver_case);
    let aggregate_query_name =
        apply_graphql_case(&format!("{}Aggregate", plural_name), resolver_case);
    let search_query_name = apply_graphql_case(&format!("{}Search", plural_name), resolver_case);
    let single_query_name = apply_graphql_case(&struct_name_str, resolver_case);
    let create_mutation_name = apply_graphql_case(&format!("create{}", struct_name), resolver_case);
    let upsert_mutation_name = apply_graphql_case(&format!("upsert{}", struct_name), resolver_case);
    let update_mutation_name = apply_graphql_case(&format!("update{}", struct_name), resolver_case);
    let update_many_mutation_name =
        apply_graphql_case(&format!("update{}", plural_name), resolver_case);
    let delete_mutation_name = apply_graphql_case(&format!("delete{}", struct_name), resolver_case);
    let delete_many_mutation_name =
        apply_graphql_case(&format!("delete{}", plural_name), resolver_case);
    let subscription_name = apply_graphql_case(&format!("{}Changed", struct_name), resolver_case);
    let keyset_query_name = apply_graphql_case(&format!("{}Keyset", plural_name), resolver_case);
    let entity_result_field_name = apply_graphql_case(&struct_name_str, field_case);
    // Updates and upserts release their committed row through the same check.
    // Dependent-delete rewriting strips this statement, keeping the internal row.
    let mutation_output_release = quote! {
        result.entity = match db.__release_graphql_mutation_output(
            ctx,
            #entity_result_field_name,
            result.entity.take(),
            #struct_name::__gom_key_where_clause(),
            #struct_name::__gom_subscription_key_values,
        ).await {
            ::std::result::Result::Ok(__gom_entity) => __gom_entity,
            ::std::result::Result::Err(__gom_err) => {
                return __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(ctx, ::std::result::Result::Err(__gom_err));
            }
        };
    };

    let where_arg_name = apply_graphql_case("where", argument_case);
    let search_arg_name = apply_graphql_case("search", argument_case);
    let order_by_arg_name = apply_graphql_case("orderBy", argument_case);
    let page_arg_name = apply_graphql_case("page", argument_case);
    let group_by_arg_name = apply_graphql_case("groupBy", argument_case);
    let metrics_arg_name = apply_graphql_case("metrics", argument_case);
    let group_limit_arg_name = apply_graphql_case("groupLimit", argument_case);
    let id_arg_name = apply_graphql_case("id", argument_case);
    let input_arg_name = apply_graphql_case("input", argument_case);
    let filter_arg_name = apply_graphql_case("filter", argument_case);
    let where_arg_description = semantic_argument_description(&where_arg_name);
    let search_arg_description = semantic_argument_description(&search_arg_name);
    let order_by_arg_description = semantic_argument_description(&order_by_arg_name);
    let page_arg_description = semantic_argument_description(&page_arg_name);
    let group_by_arg_description = semantic_argument_description(&group_by_arg_name);
    let metrics_arg_description = semantic_argument_description(&metrics_arg_name);
    let group_limit_arg_description = semantic_argument_description(&group_limit_arg_name);
    let id_arg_description = semantic_argument_description(&id_arg_name);
    let input_arg_description = semantic_argument_description(&input_arg_name);
    let filter_arg_description = semantic_argument_description(&filter_arg_name);
    let list_operation_description = format!("List {struct_name_str} records");
    let aggregate_operation_description = format!("Aggregate {struct_name_str} records");
    let single_operation_description = format!("Read one {struct_name_str} record");
    let search_operation_description = format!("Search {struct_name_str} records");
    let keyset_operation_description = format!("Page through {struct_name_str} records");
    let scan_operation_description =
        "Bounded forward authorization scan; continuation does not promise another visible row.";
    let create_operation_description = if nested_parent.is_some() {
        format!("Create one {struct_name_str} record and optional related rows in one transaction")
    } else {
        format!("Create one {struct_name_str} record")
    };
    let create_input_arg_description = if nested_parent.is_some() {
        let description = nested_create.argument_description();
        crate::entity::validate_semantic_description(&description, struct_name.span())?;
        description
    } else {
        input_arg_description.to_string()
    };
    let upsert_operation_description = format!("Create or update one {struct_name_str} record");
    let update_operation_description = format!("Update one {struct_name_str} record");
    let update_many_operation_description = format!("Update matching {struct_name_str} records");
    let delete_operation_description = format!("Delete one {struct_name_str} record");
    let delete_many_operation_description = format!("Delete matching {struct_name_str} records");
    let subscription_operation_description =
        format!("Observe changes to {struct_name_str} records");
    let subscription_operation_description = format!(
        "{} Payload selections support persisted subscribable scalars only; relation/computed/custom selections are rejected. Subscriber authority is rechecked on an event-independent jittered timer: definite denial ends with FORBIDDEN and host failures with SUBSCRIPTION_CONTINUITY_LOST. Per-event denials silently suppress events. Select exactly one root occurrence per operation. Refresh authorized queries for richer data.",
        subscription_operation_description
    );
    let page_info_field_name = apply_graphql_case("pageInfo", field_case);
    let change_kind_field_name = apply_graphql_case("changeKind", field_case);
    let source_entity_field_name = apply_graphql_case("sourceEntity", field_case);
    let source_id_field_name = apply_graphql_case("sourceId", field_case);
    let deleted_count_field_name = apply_graphql_case("deletedCount", field_case);
    let affected_count_field_name = apply_graphql_case("affectedCount", field_case);
    let upsert_result_type = quote::format_ident!("Upsert{}Result", struct_name);
    let plural_span = entity_meta
        .plural_name
        .as_ref()
        .map_or_else(|| struct_name.span(), syn::LitStr::span);
    let bulk_result_ident = |name: &str| {
        // Token parsing can discard comments. A slash cannot be part of an identifier.
        if !name.contains('/')
            && let Ok(mut ident) = syn::parse_str::<syn::Ident>(name)
        {
            ident.set_span(struct_name.span());
            return Ok(ident);
        }
        Err(syn::Error::new(
            plural_span,
            "graphql_entity plural must form valid Rust identifiers for generated bulk mutation results",
        ))
    };
    let update_many_result_type_str = format!("Update{plural_name}Result");
    let delete_many_result_type_str = format!("Delete{plural_name}Result");
    let update_many_result_type = bulk_result_ident(&update_many_result_type_str)?;
    let delete_many_result_type = bulk_result_ident(&delete_many_result_type_str)?;
    let upsert_result_type_str = format!("Upsert{}Result", struct_name);
    let subscription_key_arg_name = apply_graphql_case("key", argument_case);
    let subscription_keys_arg_name = apply_graphql_case("keys", argument_case);
    let subscription_keys_arg_description = format!(
        "Complete primary keys to observe, at most Database::subscription_key_limit (default 500); duplicates are ignored, an empty list matches nothing, and it cannot be combined with {subscription_key_arg_name}"
    );
    let KeyTypeAndSingleQueryArgs {
        key_type,
        key_type_definition,
        single_query_argument_specs,
        single_query_args,
        single_query_key_init,
    } = emit_key_type_and_single_query_args(
        struct_name,
        &primary_key_fields,
        has_composite_primary_key,
        &pk_type_ty,
        &id_arg_name,
        argument_case,
    );
    // `create_acknowledge = true` (#1618): a create hook acknowledges with
    // this entity's complete key. Emitted once, beside the key type.
    let key_type_definition = if create_acknowledge {
        quote! {
            #key_type_definition
            impl ::graphql_orm::graphql::orm::CreateAcknowledge for #struct_name {
                type Key = #key_type;
            }
        }
    } else {
        key_type_definition
    };
    let scope_arguments = |category: &str| match category {
        "list" => vec![
            ScopeTemplateArgumentSpec::complex(where_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(order_by_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(page_arg_name.clone()),
        ],
        "aggregate" => vec![
            ScopeTemplateArgumentSpec::complex(where_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(group_by_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(metrics_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(group_limit_arg_name.clone()),
        ],
        "search" => vec![
            ScopeTemplateArgumentSpec::complex(search_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(where_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(page_arg_name.clone()),
        ],
        "keyset_list" => vec![
            ScopeTemplateArgumentSpec::complex(where_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(page_arg_name.clone()),
        ],
        "single_read" => single_query_argument_specs
            .iter()
            .map(|(rust_ident, rust_type, graphql_name)| {
                ScopeTemplateArgumentSpec::scalar(
                    graphql_name.clone(),
                    rust_ident.clone(),
                    rust_type.clone(),
                )
            })
            .collect(),
        "create" | "upsert" => {
            vec![ScopeTemplateArgumentSpec::complex(input_arg_name.clone())]
        }
        // A composite-key write is addressed by its complete key object.
        "update" if composite_graphql_writes => vec![
            ScopeTemplateArgumentSpec::complex(subscription_key_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(input_arg_name.clone()),
        ],
        "delete" if composite_graphql_writes => vec![ScopeTemplateArgumentSpec::complex(
            subscription_key_arg_name.clone(),
        )],
        "update" => vec![
            ScopeTemplateArgumentSpec::scalar(
                id_arg_name.clone(),
                syn::Ident::new("id", proc_macro2::Span::call_site()),
                pk_type_ty.clone(),
            ),
            ScopeTemplateArgumentSpec::complex(input_arg_name.clone()),
        ],
        "update_many" => vec![
            ScopeTemplateArgumentSpec::complex(where_arg_name.clone()),
            ScopeTemplateArgumentSpec::complex(input_arg_name.clone()),
        ],
        "delete" => vec![ScopeTemplateArgumentSpec::scalar(
            id_arg_name.clone(),
            syn::Ident::new("id", proc_macro2::Span::call_site()),
            pk_type_ty.clone(),
        )],
        "delete_many" => {
            vec![ScopeTemplateArgumentSpec::complex(where_arg_name.clone())]
        }
        "subscription" => {
            vec![ScopeTemplateArgumentSpec::complex(filter_arg_name.clone())]
        }
        // The call sites use the known generated categories or parser-validated ones.
        _ => unreachable!("validated generated operation category"),
    };
    let scope_enforcement = |category: &str| {
        scope_enforcement_tokens(
            category,
            operation_authorizations.get(category),
            &scope_arguments(category),
        )
    };
    // A generated write hands its scope requirement to the runtime write
    // pipeline as configuration; `scope_enforcement_tokens` validates it.
    let write_scopes = |category: &str| {
        scope_enforcement(category)?;
        write_scope_tokens(
            operation_authorizations.get(category),
            &scope_arguments(category),
        )
    };
    let list_scope_enforcement = scope_enforcement("list")?;
    let aggregate_scope_enforcement = scope_enforcement("aggregate")?;
    let search_scope_enforcement = scope_enforcement("search")?;
    let keyset_list_scope_enforcement = scope_enforcement("keyset_list")?;
    let single_read_scope_enforcement = scope_enforcement("single_read")?;
    let (create_scopes, create_scope_arguments) = write_scopes("create")?;
    let (upsert_scopes, upsert_scope_arguments) = write_scopes("upsert")?;
    let (update_scopes, update_scope_arguments) = write_scopes("update")?;
    let (update_many_scopes, update_many_scope_arguments) = write_scopes("update_many")?;
    let (delete_scopes, delete_scope_arguments) = write_scopes("delete")?;
    let (delete_many_scopes, delete_many_scope_arguments) = write_scopes("delete_many")?;
    let reject_unplanned_delete_effects = if entity_meta.dependent_deletes {
        quote! {}
    } else {
        quote! {
            if ctx.data_opt::<::graphql_orm::graphql::orm::DependentDeleteGuard>().is_some() {
                return ::std::result::Result::Err(::graphql_orm::async_graphql::Error::new("Dependent delete effect plan unavailable"));
            }
        }
    };

    let subscription_scope_enforcement = scope_enforcement("subscription")?;
    let key_condition_method = emit_key_condition_method(
        backend,
        struct_name,
        &key_type,
        &primary_key_fields,
        first_primary_key,
        has_composite_primary_key,
        &pk_type_ty,
    );
    let SubscriptionPropagationEmission {
        subscription_key_visibility,
        subscription_key_method,
        subscription_identity_type,
        subscription_extra_key_field,
        subscription_key_initializer,
        propagated_event_id,
        propagation_entity_key,
        propagated_subscription_emitter,
        propagation_blocks,
    } = emit_subscription_propagation_helpers(SubscriptionPropagationInput {
        input,
        fields,
        entity_meta: &entity_meta,
        backend,
        struct_name,
        backend_marker: &backend_marker,
        resolver_auth_mode: &resolver_auth_mode,
        rls_request_guard: &rls_request_guard,
        primary_key_fields: &primary_key_fields,
        has_composite_primary_key,
        pk_field: &pk_field,
        pk_type: &pk_type,
        key_type: &key_type,
        changed_event: &changed_event,
        subscription_name: &subscription_name,
        subscription_scope_enforcement: &subscription_scope_enforcement,
        changed_replay,
        keyset_parts: keyset_parts.as_deref(),
        propagated_relations: &propagated_relations,
    })?;

    let WriteFieldsPlan {
        create_input_fields,
        graphql_create_input_fields,
        create_input_from_graphql_fields,
        update_input_fields,
        graphql_update_input_fields,
        update_input_from_graphql_fields,
        insert_binds_graphql,
        insert_binds_repo,
        shared_create_fields,
        update_input_checks,
        upsert_unsigned_checks,
        create_input_checks,
        upsert_temporal_checks,
        repository_create_temporal_checks,
        create_client_supplied,
        update_client_supplied,
        repository_entity_hook_asks,
        upsert_change_binds_repo,
        changed_where_fields,
        nested_input_fields,
        nested_input_conversion,
        nested_context_bindings,
        update_assignment_helpers,
        update_assignments_shared_with_graphql,
        update_assignments_repo_call,
        update_assignments_graphql_call,
        has_updated_at_column,
        upsert_clock_expr,
        upsert_clock,
        repository_updated_at,
        graphql_updated_at,
        insert_sql,
        upsert_insert_columns,
        upsert_insert_values_numbered,
        upsert_update_columns,
        create_mutation_field_literals,
        created_pk_init,
        prepend_pk_bind,
        upsert_change_field_literals,
        upsert_update_column_literals,
        upsert_insert_column_literals,
        upsert_insert_value_literals,
        upsert_conflict_column_literals,
        searchable_field_match,
    } = build_write_fields_plan(WriteFieldsInput {
        input,
        fields,
        backend,
        struct_name,
        update_input: &update_input,
        sql_table_name: &sql_table_name,
        graphql_rename_fields,
        serde_rename_all,
        auto_generated_pk,
        mssql_identity_pk,
        external_create_receipt: entity_meta.external_create_receipt,
        pk_field: &pk_field,
        pk_type_ty: &pk_type_ty,
        pk_column,
        pk_is_uuid,
        created_pk_value: &created_pk_value,
        upsert_config: upsert_config.as_ref(),
        upsert_bound_keys: &upsert_bound_keys,
        supports_nested_create,
        nested_create: &nested_create,
    })?;
    let mut select_columns: Vec<String> = Vec::new();
    for f in fields {
        let meta = parse_field_metadata(f)?;
        if meta.is_relation || meta.skip_db {
            continue;
        }
        let Some(name) = f.ident.as_ref().map(ToString::to_string) else {
            continue;
        };
        let db_col = meta.db_column.unwrap_or(name);
        select_columns.push(backend_select_column_sql(
            backend,
            &db_col,
            meta.spatial.is_some(),
            meta.mssql_money,
        ));
    }
    let select_columns_sql = select_columns.join(", ");
    let composite_select_columns_sql = if backend == BackendKind::Mssql {
        select_columns_sql.clone()
    } else {
        select_columns
            .iter()
            .map(|column| backend_delimit_identifier_path(backend, column))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let cas_output_columns_sql = composite_select_columns_sql.clone();

    // Generate additional type names
    let edge_type = quote::format_ident!("{}Edge", struct_name);
    let connection_type = quote::format_ident!("{}Connection", struct_name);
    let search_edge_type = quote::format_ident!("{}SearchEdge", struct_name);
    let search_connection_type = quote::format_ident!("{}SearchConnection", struct_name);
    let edge_type_str = format!("{}Edge", struct_name);
    let connection_type_str = format!("{}Connection", struct_name);
    let search_edge_type_str = format!("{}SearchEdge", struct_name);
    let search_connection_type_str = format!("{}SearchConnection", struct_name);
    let create_input_str = if nested_parent.is_some() {
        format!("Create{struct_name}WithChildrenInput")
    } else {
        format!("Create{struct_name}Input")
    };
    let update_input_str = format!("Update{}Input", struct_name);
    let result_type_str = format!("{}Result", struct_name);
    let changed_event_str = format!("{}ChangedEvent", struct_name);
    let ChangedFrameEmission {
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
    } = emit_changed_frame_and_replay(ChangedFrameInput {
        entity_meta: &entity_meta,
        struct_name,
        changed_event: &changed_event,
        changed_event_str: &changed_event_str,
        changed_replay,
        argument_case,
        field_case_rule,
        subscription_name: &subscription_name,
        has_composite_primary_key,
        key_type: &key_type,
        subscription_identity_type: &subscription_identity_type,
        change_kind_field_name: &change_kind_field_name,
        source_entity_field_name: &source_entity_field_name,
        source_id_field_name: &source_id_field_name,
        entity_result_field_name: &entity_result_field_name,
    });
    let mut has_search = false;
    for f in fields {
        let m = parse_field_metadata(f)?;
        if m.search.is_some() || !m.search_json.is_empty() || m.search_relation.is_some() {
            has_search = true;
            break;
        }
    }
    let PublicMutationAvailability {
        generates_public_create,
        generates_public_upsert,
        generates_public_update,
    } = validate_mutation_shapes_and_policies(MutationShapesValidationInput {
        struct_name,
        entity_meta: &entity_meta,
        fields,
        operation_authorizations: &operation_authorizations,
        has_search,
        keyset_parts: keyset_parts.as_deref(),
        graphql_create_input_fields: &graphql_create_input_fields,
        graphql_update_input_fields: &graphql_update_input_fields,
        supports_nested_create,
        generates_standard_write_surface,
        composite_graphql_writes,
        mutations_disabled,
        has_notify_handler,
        nested_create: &nested_create,
        nested_input_fields: &nested_input_fields,
        graphql_upsert_enabled,
        argument_case,
        id_arg_name: &id_arg_name,
        key_arg_name: &subscription_key_arg_name,
        managed_version_field_present: managed_version_field.is_some(),
        expected_version_arg_name: &expected_version_arg_name,
    })?;
    // Every supported entity profile emits a real Changed subscription,
    // independently of whether it can generate standard GraphQL mutations.
    let resolver_schema_signature = generated_resolver_schema_signature(
        struct_name,
        fields,
        &entity_meta,
        backend,
        graphql_rename_fields,
        serde_rename_all,
        auto_generated_pk,
    )?;
    let query_resolver_auth_mode = if let Some(auth) = entity_meta.auth.as_deref() {
        let mode = crate::entity::resolver_auth_mode_value_tokens(auth, struct_name.span())?;
        quote! { ::std::option::Option::Some(#mode) }
    } else {
        quote! { ::std::option::Option::None }
    };
    let query_context = queries::QueryContext {
        struct_name,
        backend_marker: &backend_marker,
        resolver_auth_mode: &query_resolver_auth_mode,
        authenticated_directive: &authenticated_directive,
        rls_request_guard: &rls_request_guard,
        entity_name_lit: &entity_name_lit,
        where_input: &where_input,
        where_arg_name: &where_arg_name,
        where_arg_description: &where_arg_description,
        page_arg_name: &page_arg_name,
        page_arg_description: &page_arg_description,
        order_by_arg_name: &order_by_arg_name,
        order_by_arg_description: &order_by_arg_description,
        field_case_rule,
        page_info_field_name: &page_info_field_name,
        connection_type: &connection_type,
        filter_read_authorization: queries::filter_read_authorization(struct_name, &backend_marker),
    };

    let read_repository_key_methods = queries::repository_key_methods(
        &query_context,
        queries::RepositoryKeyMethodsInput {
            pk_type_ty: &pk_type_ty,
            pool_type: &pool_type,
            key_type: &key_type,
            has_composite_primary_key,
        },
    );

    // An entity without generated writes still contributes a mutation object,
    // so it carries one hidden placeholder field. The field is described in the
    // operation catalogue like any root field: its authorization requirement is
    // unsatisfiable and its resolver refuses every request.
    let omitted_query_root = quote! {
        pub type #queries_struct = ::graphql_orm::async_graphql::EmptyMutation;
    };
    let omitted_mutation_root = quote! {
        pub type #mutations_struct = ::graphql_orm::async_graphql::EmptyMutation;
    };
    let omitted_subscription_root = quote! {
        pub type #subscriptions_struct = ::graphql_orm::graphql::subscriptions::OmittedSubscription;
    };
    let emits_write_placeholder = (has_composite_primary_key || schema_policy_read_only)
        && backend != BackendKind::Mssql
        && !entity_meta.append_only
        && !composite_graphql_writes;
    // Named per entity, so several placeholders merge into one mutation root
    // without sharing a coordinate. No leading underscore: some routers drop
    // underscore root fields from the contract they bind descriptors to, and
    // would then refuse this field's descriptor as describing an absent field.
    // An append-only entity without a public create field has no generated
    // write either; its mutation object carries the same placeholder.
    let emits_append_only_write_placeholder = entity_meta.append_only && !generates_public_create;
    let write_placeholder_field = format!("gom{struct_name}WritesUnavailable");
    let write_placeholder_description = "Unavailable placeholder: this entity serves no generated writes, and every request is refused";
    let composite_write_stubs = if mutations_disabled && !entity_meta.append_only {
        omitted_mutation_root.clone()
    } else if emits_write_placeholder {
        quote! {
            #[derive(Default)]
            pub struct #mutations_struct;

            #[::graphql_orm::async_graphql::Object]
            impl #mutations_struct {
                #[doc = #write_placeholder_description]
                #[graphql(name = #write_placeholder_field, visible = false)]
                async fn __gom_composite_key_writes_unavailable(
                    &self,
                ) -> ::graphql_orm::async_graphql::Result<bool> {
                    ::std::result::Result::Err(::graphql_orm::graphql::errors::OrmPublicError::forbidden().into_graphql_error())
                }
            }

        }
    } else {
        quote! {}
    };

    let is_repository_entity = crate::entity::has_repository_entity_attribute(&input.attrs);
    let has_propagation = !propagation_blocks.is_empty();
    let has_companions = !entity_meta.changed_companions.is_empty();
    let (search_rebuild_methods, has_search_write_maintenance) = emit_search_maintenance(
        backend,
        &backend_marker,
        &pk_type_ty,
        has_search,
        schema_policy_read_only,
        has_composite_primary_key,
    );
    let queue_changed_event_is_async =
        has_search_write_maintenance || has_propagation || has_companions;
    let UpsertHelpersEmission {
        upsert_result_definition,
        upsert_key_column_literals,
        upsert_helper_methods,
        principal_key_assertions,
        upsert_bound_key_pairs,
        principal_key_update_reset,
    } = emit_upsert_helpers(
        backend,
        struct_name,
        &create_input,
        &upsert_result_type,
        &upsert_result_type_str,
        field_case_rule,
        &entity_result_field_name,
        mutations_disabled,
        upsert_config.as_ref(),
        &upsert_bound_keys,
    );
    let TransientInputs {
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
    } = build_transient_inputs(&entity_meta, argument_case);
    let (upsert_graphql_method, upsert_lookup_impl) =
        mutations::upsert::resolver(mutations::upsert::ResolverInput {
            upsert_operation_description: &upsert_operation_description,
            upsert_mutation_name: &upsert_mutation_name,
            upsert_requires_scopes: &upsert_requires_scopes,
            authenticated_directive: &authenticated_directive,
            input_arg_name: &input_arg_name,
            input_arg_description: &input_arg_description,
            graphql_create_input: &graphql_create_input,
            upsert_result_type: &upsert_result_type,
            upsert_scope_arguments: &upsert_scope_arguments,
            backend_marker: &backend_marker,
            struct_name,
            create_input: &create_input,
            create_client_supplied: &create_client_supplied,
            pre_transform_checks: &graphql_input_checks(&upsert_temporal_checks),
            notify_on_created: &notify_on_created_resolver,
            notify_on_updated: &notify_on_updated_resolver,
            mutation_output_release: &mutation_output_release,
            generates_public_upsert: !mutations_disabled && generates_public_upsert,
            bound_keys: &upsert_bound_key_pairs,
            primary_key_mssql_type: first_primary_key.meta.mssql_type.as_deref(),
            transient_arg_name: transient_arg_name
                .as_deref()
                .filter(|_| upsert_has_transient),
            transient_argument: &upsert_transient_argument,
            transient_store: &upsert_transient_store,
            acknowledge: entity_meta.upsert_acknowledge.is_some(),
        });
    let upsert_lookup_impl = if entity_meta
        .mutation_shapes
        .as_ref()
        .is_none_or(|shapes| shapes.iter().any(|shape| shape == "upsert"))
    {
        upsert_lookup_impl
    } else {
        quote! {}
    };
    // The write authority and every generated hook event key a composite row
    // on its complete key, never on its first key column alone.
    let generated_write_key = if has_composite_primary_key {
        quote! {
            ::graphql_orm::graphql::orm::composite_key_id(
                &#struct_name::__gom_key_values(&(#propagation_entity_key))
            )
        }
    } else {
        pk_id_for_entity.clone()
    };
    let mut generated_write_config = emit_generated_write_config(
        struct_name,
        &backend_marker,
        &resolver_auth_mode,
        &generated_write_key,
        &upsert_lookup_impl,
        &create_mutation_name,
        &create_scopes,
        &upsert_mutation_name,
        &upsert_scopes,
        &update_mutation_name,
        &update_scopes,
        &update_many_mutation_name,
        &update_many_scopes,
        &delete_mutation_name,
        &delete_scopes,
        &delete_many_mutation_name,
        &delete_many_scopes,
        composite_graphql_writes,
        has_propagation
            && (generates_standard_write_surface
                || composite_repository_mutations
                || entity_meta.append_only),
        &entity_meta.changed_companions,
    );
    generated_write_config.extend(
        super::repository_extensions::emit_changed_companion_source_impls(
            struct_name,
            &entity_meta.changed_companions,
            &primary_key_fields,
            managed_version_column,
            has_updated_at_column,
        ),
    );
    let mssql_composite_writes = composite_repository_mutations && backend == BackendKind::Mssql;
    // SQL Server reports the stored row's key in an upsert's hook events.
    let repository_upsert_entity_id = if mssql_composite_writes {
        quote! { Self::__gom_event_id(&Self::__gom_entity_key(entity)) }
    } else {
        pk_id_for_entity.clone()
    };
    let (upsert_repository_method, upsert_trait_impl) =
        emit_upsert_repository_and_trait(UpsertRepositoryInput {
            backend,
            struct_name,
            backend_marker: &backend_marker,
            table_name,
            sql_table_name: &sql_table_name,
            select_columns_sql: &select_columns_sql,
            create_input: &create_input,
            upsert_config: upsert_config.as_ref(),
            composite_repository_mutations,
            upsert_key_column_literals: &upsert_key_column_literals,
            upsert_insert_columns: &upsert_insert_columns,
            upsert_insert_values_numbered: &upsert_insert_values_numbered,
            upsert_update_columns: &upsert_update_columns,
            upsert_clock_expr,
            managed_version_column,
            upsert_insert_column_literals: &upsert_insert_column_literals,
            upsert_insert_value_literals: &upsert_insert_value_literals,
            upsert_conflict_column_literals: &upsert_conflict_column_literals,
            upsert_update_column_literals: &upsert_update_column_literals,
            managed_version_column_option: &managed_version_column_option,
            create_mutation_field_literals: &create_mutation_field_literals,
            upsert_change_field_literals: &upsert_change_field_literals,
            upsert_unsigned_checks: &upsert_unsigned_checks,
            repository_create_temporal_checks: &repository_create_temporal_checks,
            upsert_clock: &upsert_clock,
            created_pk_init: &created_pk_init,
            created_pk_id_string: &created_pk_id_string,
            prepend_pk_bind: &prepend_pk_bind,
            insert_binds_repo: &insert_binds_repo,
            upsert_change_binds_repo: &upsert_change_binds_repo,
            repository_upsert_entity_id: &repository_upsert_entity_id,
            queue_changed_event_is_async,
            has_propagation,
            has_companions,
        });
    let (cas_helper_methods, cas_trait_impl) = emit_cas_surface(
        backend,
        struct_name,
        &backend_marker,
        table_name,
        pk_column,
        &cas_output_columns_sql,
        &pk_type_ty,
        &where_input,
        &update_input,
        version_field.as_ref(),
        &update_assignments_repo_call,
        &repository_updated_at,
    );
    let scan_connection_type = quote::format_ident!("{}AuthorizedScanPage", struct_name);
    let scan_query_name = apply_graphql_case(&format!("{}Scan", plural_name), resolver_case);
    let queries::KeysetEmission {
        repository_methods: keyset_repository_methods,
        transaction_trait: keyset_trait_impl,
        definitions: authorized_keyset_definitions,
        resolvers: keyset_graphql_method,
    } = queries::keyset(
        &query_context,
        queries::KeysetInput {
            scan_connection_type: &scan_connection_type,
            keyset_operation_description: &keyset_operation_description,
            keyset_query_skip: &keyset_query_skip,
            keyset_query_name: &keyset_query_name,
            keyset_list_requires_scopes: &keyset_list_requires_scopes,
            keyset_list_scope_enforcement: &keyset_list_scope_enforcement,
            scan_operation_description,
            scan_query_skip: &scan_query_skip,
            scan_query_name: &scan_query_name,
            primary_key_fields: &primary_key_fields,
            fields,
            graphql_rename_fields,
            serde_rename_all,
            backend,
            keyset_parts: keyset_parts.as_deref(),
            derived_scalars: &resolved_derived_scalars,
            derived_columns: &derived_column_infos,
        },
    )?;

    let (search_connection_definitions, search_query_method, search_repository_method) =
        queries::search(
            &query_context,
            queries::SearchInput {
                search_edge_type_str: &search_edge_type_str,
                search_edge_type: &search_edge_type,
                search_connection_type_str: &search_connection_type_str,
                search_connection_type: &search_connection_type,
                search_operation_description: &search_operation_description,
                search_query_skip: &search_query_skip,
                search_query_name: &search_query_name,
                search_requires_scopes: &search_requires_scopes,
                search_arg_name: &search_arg_name,
                search_arg_description: &search_arg_description,
                search_scope_enforcement: &search_scope_enforcement,
                pool_type: &pool_type,
                has_search,
            },
        );
    let retention_surface = emit_retention_surface(
        backend,
        struct_name,
        &backend_marker,
        &where_input,
        &entity_meta,
        &primary_key_fields,
        has_composite_primary_key,
        &pk_field,
        pk_is_bytes,
        queue_changed_event_is_async,
        has_propagation,
    );
    // A committed create does not grant permission to disclose the resulting row.
    // Keep ordinary and append-only GraphQL creates on the same release contract.
    let create_output_authorization = quote! {
        let entity = match db.__release_graphql_mutation_output(
            ctx,
            #entity_result_field_name,
            ::std::option::Option::Some(entity),
            #struct_name::__gom_key_where_clause(),
            #struct_name::__gom_subscription_key_values,
        ).await {
            ::std::result::Result::Ok(__gom_entity) => __gom_entity,
            ::std::result::Result::Err(__gom_err) => {
                return __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(ctx, ::std::result::Result::Err(__gom_err));
            }
        };
    };
    let create_replayed_output_authorization = quote! {
        let entity = match db.__release_graphql_replayed_mutation_output(
            ctx,
            #entity_result_field_name,
            ::std::option::Option::Some(entity),
            #struct_name::__gom_key_where_clause(),
            #struct_name::__gom_subscription_key_values,
        ).await {
            ::std::result::Result::Ok(__gom_entity) => __gom_entity,
            ::std::result::Result::Err(__gom_err) => {
                return __gom_outcome.finish_for::<#struct_name, _, #backend_marker>(ctx, ::std::result::Result::Err(__gom_err));
            }
        };
    };
    // Ordinary and append-only GraphQL creates use one resolver pipeline. Only
    // key/event representation varies; the append-only object emits no other writes.
    let created_key_init = if has_composite_primary_key {
        let components = primary_key_fields.iter().map(|key| {
            let field = &key.field_name;
            quote! { #field: input.#field.clone() }
        });
        quote! { let created_pk = #key_type { #(#components),* }; }
    } else {
        created_pk_init.clone()
    };
    let created_key_id = if has_composite_primary_key {
        quote! { ::graphql_orm::graphql::orm::composite_key_id(&#struct_name::__gom_key_values(&created_pk)) }
    } else {
        created_pk_id_string.clone()
    };
    let create_graphql_entity_id = if has_composite_primary_key {
        quote! { ::graphql_orm::graphql::orm::composite_key_id(
            &#struct_name::__gom_key_values(&(#propagation_entity_key))
        ) }
    } else {
        pk_id_for_entity.clone()
    };
    let (create_hook_input_key_id, create_hook_row_key_id) = if has_composite_primary_key {
        let input_id = quote! {
            ::graphql_orm::__private::write_pipeline::__generated_create_composite_hook_id(
                (), |_| #struct_name::__gom_key_values(created_pk),
            )
        };
        let row_id = quote! {
            ::graphql_orm::__private::write_pipeline::__generated_create_composite_hook_id(
                #propagation_entity_key, #struct_name::__gom_key_values,
            )
        };
        (input_id, row_id)
    } else {
        // Match method lookup on the inline resolver's key place. Calling
        // to_string on &Key can select Display over an inherent Key method.
        let input_id = if pk_is_bytes {
            quote! { ::graphql_orm::graphql::orm::binary_key_id(created_pk) }
        } else {
            quote! { (*created_pk).to_string() }
        };
        (
            quote! { (#input_id, ()) },
            quote! { (#create_graphql_entity_id, ()) },
        )
    };
    let create_output_binding = if has_notify_handler {
        // Retain the committed row for notification after the output checks.
        quote! { let entity = entity.clone(); }
    } else {
        quote! {}
    };
    let shared_create_field_descriptor = quote! {
        impl #struct_name {
            #[doc(hidden)]
            #[allow(dead_code)]
            const __GOM_CREATE_FIELDS: &'static [
                ::graphql_orm::graphql::orm::GeneratedCreateField<#create_input>
            ] = &[#(#shared_create_fields),*];
        }
    };
    let (create_input_definition, create_method, nested_child_definition) =
        mutations::create::create(mutations::create::CreateInput {
            create_input_str: &create_input_str,
            field_case_rule,
            graphql_create_input: &graphql_create_input,
            graphql_create_input_fields: &graphql_create_input_fields,
            create_input: &create_input,
            create_input_from_graphql_fields: &create_input_from_graphql_fields,
            create_operation_description: &create_operation_description,
            create_mutation_name: &create_mutation_name,
            create_requires_scopes: &create_requires_scopes,
            authenticated_directive: &authenticated_directive,
            input_arg_name: &input_arg_name,
            input_arg_description: &create_input_arg_description,
            result_type: &create_result_type,
            create_receipt: entity_meta.create_receipt.as_ref(),
            external_create_receipt: entity_meta.external_create_receipt,
            transient_required: entity_meta
                .transient_input
                .as_ref()
                .is_some_and(|arg| arg.required),
            create_scope_arguments: &create_scope_arguments,
            create_key_type: &key_type,
            backend_marker: &backend_marker,
            struct_name,
            create_client_supplied: &create_client_supplied,
            created_key_init: &created_key_init,
            insert_sql: &insert_sql,
            pre_transform_checks: &graphql_input_checks(&create_input_checks),
            post_transform_checks: &graphql_input_checks(&repository_create_temporal_checks),
            prepend_pk_bind: &prepend_pk_bind,
            insert_binds_graphql: &insert_binds_graphql,
            create_mutation_field_literals: &create_mutation_field_literals,
            create_hook_input_key_id: &create_hook_input_key_id,
            create_hook_row_key_id: &create_hook_row_key_id,
            is_append_only: entity_meta.append_only,
            is_composite_repository: composite_graphql_writes,
            create_output_binding: &create_output_binding,
            create_output_authorization: &create_output_authorization,
            create_replayed_output_authorization: &create_replayed_output_authorization,
            create_acknowledge,
            mssql_identity_pk,
            result_error_code_none: &create_result_fields,
            notify_on_created: &notify_on_created_resolver,
            generates_public_create: !mutations_disabled && generates_public_create,
            nested_parent: nested_parent.as_ref(),
            nested_child: (!nested_create.keys.is_empty()).then_some(nested_create::Child {
                backend,
                keys: &nested_create.keys,
                columns: &nested_create.child_columns,
                context_bindings: &nested_context_bindings,
                supplied_pk: (!auto_generated_pk
                    && (!first_primary_key.meta.skip_input || first_primary_key.meta.input_only))
                    .then_some(&pk_field),
                fields: &nested_input_fields,
                conversion: &nested_input_conversion,
                tenant: nested_create.child_tenant,
                owner: nested_create.child_owner,
            }),
            transient_arg_name: create_has_transient
                .then_some(transient_arg_name.as_deref())
                .flatten(),
            transient_argument: &create_transient_argument,
            transient_store: &create_transient_store,
            has_transient_input: create_has_transient,
            prepare_create,
        });

    let generated_subscription_surface =
        emit_generated_subscription_surface(SubscriptionSurfaceInput {
            entity_meta: &entity_meta,
            struct_name,
            entity_name_lit: &entity_name_lit,
            entity_result_field_name: &entity_result_field_name,
            backend_marker: &backend_marker,
            resolver_auth_mode: &resolver_auth_mode,
            authenticated_directive: &authenticated_directive,
            rls_request_guard: &rls_request_guard,
            subscriptions_disabled,
            omitted_subscription_root: &omitted_subscription_root,
            subscriptions_struct: &subscriptions_struct,
            subscription_operation_description: &subscription_operation_description,
            subscription_name: &subscription_name,
            subscription_requires_scopes: &subscription_requires_scopes,
            subscription_scope_enforcement: &subscription_scope_enforcement,
            filter_arg_name: &filter_arg_name,
            filter_arg_description: &filter_arg_description,
            key_type: &key_type,
            subscription_key_arg_name: &subscription_key_arg_name,
            subscription_keys_arg_name: &subscription_keys_arg_name,
            subscription_keys_arg_description: &subscription_keys_arg_description,
            subscription_started_arg: &subscription_started_arg,
            subscription_after_arg: &subscription_after_arg,
            has_composite_primary_key,
            changed_started,
            changed_replay,
            changed_frame: &changed_frame,
            changed_event: &changed_event,
            changed_payload_type: &changed_payload_type,
            changed_payload_value: &changed_payload_value,
            open_changed: &open_changed,
            after_arg: &after_arg,
            replay_adapter: &replay_adapter,
            changed_where_fields: &changed_where_fields,
            argument_case,
        });
    let append_only_surface = emit_append_only_surface(AppendOnlySurfaceInput {
        backend,
        entity_meta: &entity_meta,
        struct_name,
        entity_name_lit: &entity_name_lit,
        sql_table_name: &sql_table_name,
        select_columns_sql: &select_columns_sql,
        primary_key_fields: &primary_key_fields,
        pk_type_ty: &pk_type_ty,
        mssql_identity_pk,
        backend_marker: &backend_marker,
        has_composite_primary_key,
        mutations_disabled,
        emits_append_only_write_placeholder,
        write_placeholder_description,
        write_placeholder_field: &write_placeholder_field,
        pk_id_for_entity: &pk_id_for_entity,
        result_type_str: &result_type_str,
        field_case_rule,
        result_type: &result_type,
        result_error_code_field: &result_error_code_field,
        entity_result_field_name: &entity_result_field_name,
        omitted_mutation_root: &omitted_mutation_root,
        mutations_struct: &mutations_struct,
        create_method: &create_method,
        changed_event_str: &changed_event_str,
        changed_event: &changed_event,
        change_kind_field_name: &change_kind_field_name,
        subscription_identity_type: &subscription_identity_type,
        subscription_extra_key_field: &subscription_extra_key_field,
        source_entity_field_name: &source_entity_field_name,
        source_id_field_name: &source_id_field_name,
        create_input: &create_input,
        create_input_fields: &create_input_fields,
        shared_create_field_descriptor: &shared_create_field_descriptor,
        create_input_definition: &create_input_definition,
        changed_frame_object: &changed_frame_object,
        generated_subscription_surface: &generated_subscription_surface,
        subscription_key_method: &subscription_key_method,
        propagated_subscription_emitter: &propagated_subscription_emitter,
        subscription_key_visibility: &subscription_key_visibility,
        propagation_blocks: &propagation_blocks,
        has_search_write_maintenance,
        is_repository_entity,
        changed_replay,
        propagation_entity_key: &propagation_entity_key,
        propagated_event_id: &propagated_event_id,
        subscription_key_initializer: &subscription_key_initializer,
        insert_sql: &insert_sql,
        create_mutation_field_literals: &create_mutation_field_literals,
        created_key_init: &created_key_init,
        created_key_id: &created_key_id,
        prepend_pk_bind: &prepend_pk_bind,
        insert_binds_repo: &insert_binds_repo,
        repository_create_temporal_checks: &repository_create_temporal_checks,
        keyset_trait_impl: &keyset_trait_impl,
    });
    let composite_mutation_surface =
        emit_composite_mutation_surface(CompositeMutationSurfaceInput {
            backend,
            composite_repository_mutations,
            mssql_composite_writes,
            table_name,
            composite_select_columns_sql: &composite_select_columns_sql,
            primary_key_fields: &primary_key_fields,
            upsert_config: upsert_config.as_ref(),
            struct_name,
            entity_name_lit: &entity_name_lit,
            backend_marker: &backend_marker,
            create_input: &create_input,
            create_input_fields: &create_input_fields,
            shared_create_field_descriptor: &shared_create_field_descriptor,
            update_input: &update_input,
            update_input_fields: &update_input_fields,
            update_assignment_helpers: &update_assignment_helpers,
            key_type: &key_type,
            where_input: &where_input,
            changed_event: &changed_event,
            has_search_write_maintenance,
            has_propagation,
            is_repository_entity,
            changed_replay,
            changed_companions: &entity_meta.changed_companions,
            upsert_helper_methods: &upsert_helper_methods,
            upsert_repository_method: &upsert_repository_method,
            upsert_insert_columns: &upsert_insert_columns,
            upsert_insert_values_numbered: &upsert_insert_values_numbered,
            upsert_insert_column_literals: &upsert_insert_column_literals,
            upsert_insert_value_literals: &upsert_insert_value_literals,
            create_mutation_field_literals: &create_mutation_field_literals,
            managed_version_column,
            managed_version_column_option: &managed_version_column_option,
            insert_binds_repo: &insert_binds_repo,
            repository_create_temporal_checks: &repository_create_temporal_checks,
            update_input_checks: &update_input_checks,
            update_assignments_repo_call: &update_assignments_repo_call,
            repository_updated_at: &repository_updated_at,
            repository_version_assignment: &repository_version_assignment,
            upsert_trait_impl: &upsert_trait_impl,
        });
    let SetDeleteAndBoundedEmission {
        set_delete_model_impl,
        single_bounded_repository_methods,
        single_bounded_trait_impls,
    } = emit_set_delete_and_bounded_surfaces(
        struct_name,
        &backend_marker,
        &key_type,
        &where_input,
        &update_input,
        &entity_meta,
        generates_standard_write_surface,
        composite_repository_mutations,
        has_composite_primary_key,
        schema_policy_read_only,
        &pk_id_for_entity,
        queue_changed_event_is_async,
        has_propagation,
    );
    if entity_meta.aggregate_source && !entity_meta.aggregate {
        return Err(syn::Error::new_spanned(
            struct_name,
            "aggregate_source = true requires aggregate = true",
        ));
    }
    let (aggregate_definitions, aggregate_query_method, aggregate_row_type) = queries::aggregate(
        &query_context,
        queries::AggregateInput {
            source_entity_field_name: &source_entity_field_name,
            aggregate_metric_input: &aggregate_metric_input,
            aggregate_field: &aggregate_field,
            aggregate_operation_description: &aggregate_operation_description,
            aggregate_query_skip: &aggregate_query_skip,
            aggregate_query_name: &aggregate_query_name,
            aggregate_requires_scopes: &aggregate_requires_scopes,
            group_by_arg_name: &group_by_arg_name,
            group_by_arg_description: &group_by_arg_description,
            metrics_arg_name: &metrics_arg_name,
            metrics_arg_description: &metrics_arg_description,
            group_limit_arg_name: &group_limit_arg_name,
            group_limit_arg_description: &group_limit_arg_description,
            aggregate_scope_enforcement: &aggregate_scope_enforcement,
            entity_meta: &entity_meta,
        },
    );
    let super::metadata::MetadataAndFederationEmission {
        federation_entity_resolvers,
        node_id_entity_resolver,
        disabled_mutation_fields,
        operation_metadata_impl,
    } = emit_operation_metadata_and_federation(MetadataAndFederationInput {
        backend,
        entity_meta: &entity_meta,
        struct_name,
        entity_name_lit: &entity_name_lit,
        table_name,
        resolver_schema_signature: &resolver_schema_signature,
        fields,
        graphql_rename_fields,
        serde_rename_all,
        argument_case,
        primary_key_fields: &primary_key_fields,
        first_primary_key,
        has_composite_primary_key,
        composite_graphql_writes,
        id_arg_name: &id_arg_name,
        backend_marker: &backend_marker,
        query_resolver_auth_mode: &query_resolver_auth_mode,
        operation_authorizations: &operation_authorizations,
        queries_disabled,
        mutations_disabled,
        subscriptions_disabled,
        backend_writable,
        schema_policy_read_only,
        has_search,
        keyset_parts: keyset_parts.as_deref(),
        generates_public_create,
        generates_public_upsert,
        generates_public_update,
        emits_write_placeholder,
        emits_append_only_write_placeholder,
        write_placeholder_field: &write_placeholder_field,
        write_placeholder_description,
        list_query_name: &list_query_name,
        list_operation_description: &list_operation_description,
        connection_type: &connection_type,
        list_operation_authorization: &list_operation_authorization,
        aggregate_query_name: &aggregate_query_name,
        aggregate_operation_description: &aggregate_operation_description,
        aggregate_row_type: &aggregate_row_type,
        aggregate_operation_authorization: &aggregate_operation_authorization,
        search_query_name: &search_query_name,
        search_operation_description: &search_operation_description,
        search_connection_type: &search_connection_type,
        search_operation_authorization: &search_operation_authorization,
        keyset_query_name: &keyset_query_name,
        keyset_operation_description: &keyset_operation_description,
        keyset_list_operation_authorization: &keyset_list_operation_authorization,
        scan_query_name: &scan_query_name,
        scan_operation_description,
        scan_connection_type: &scan_connection_type,
        single_query_name: &single_query_name,
        single_operation_description: &single_operation_description,
        single_read_operation_authorization: &single_read_operation_authorization,
        create_mutation_name: &create_mutation_name,
        create_operation_description: &create_operation_description,
        result_type: &result_type,
        create_result_type: &create_result_type,
        create_operation_authorization: &create_operation_authorization,
        subscription_name: &subscription_name,
        subscription_operation_description: &subscription_operation_description,
        changed_payload_type: &changed_payload_type,
        subscription_operation_authorization: &subscription_operation_authorization,
        upsert_mutation_name: &upsert_mutation_name,
        upsert_operation_description: &upsert_operation_description,
        upsert_result_type: &upsert_result_type,
        upsert_operation_authorization: &upsert_operation_authorization,
        update_mutation_name: &update_mutation_name,
        update_operation_description: &update_operation_description,
        update_operation_authorization: &update_operation_authorization,
        update_many_mutation_name: &update_many_mutation_name,
        update_many_operation_description: &update_many_operation_description,
        update_many_result_type: &update_many_result_type,
        update_many_operation_authorization: &update_many_operation_authorization,
        delete_mutation_name: &delete_mutation_name,
        delete_operation_description: &delete_operation_description,
        delete_operation_authorization: &delete_operation_authorization,
        delete_many_mutation_name: &delete_many_mutation_name,
        delete_many_operation_description: &delete_many_operation_description,
        delete_many_result_type: &delete_many_result_type,
        delete_many_operation_authorization: &delete_many_operation_authorization,
        generated_write_config: &generated_write_config,
        upsert_lookup_impl: &upsert_lookup_impl,
    })?;
    let (
        generated_propagation_driver,
        readonly_composite_changed,
        computed_field_invalidation_target,
    ) = emit_propagation_and_readonly_changed(PropagationAndReadonlyChangedInput {
        primary_key_fields: &primary_key_fields,
        entity_meta: &entity_meta,
        struct_name,
        backend_marker: &backend_marker,
        key_type: &key_type,
        has_composite_primary_key,
        schema_policy_read_only,
        backend_writable,
        repository_entity_hook_asks,
        subscription_key_visibility: &subscription_key_visibility,
        propagation_blocks: &propagation_blocks,
        changed_event: &changed_event,
        changed_event_str: &changed_event_str,
        field_case_rule,
        change_kind_field_name: &change_kind_field_name,
        subscription_identity_type: &subscription_identity_type,
        subscription_extra_key_field: &subscription_extra_key_field,
        source_entity_field_name: &source_entity_field_name,
        source_id_field_name: &source_id_field_name,
        entity_result_field_name: &entity_result_field_name,
        changed_frame_object: &changed_frame_object,
        generated_subscription_surface: &generated_subscription_surface,
        subscription_key_method: &subscription_key_method,
        propagated_subscription_emitter: &propagated_subscription_emitter,
        propagation_entity_key: &propagation_entity_key,
        propagated_event_id: &propagated_event_id,
        subscription_key_initializer: &subscription_key_initializer,
        pk_id_for_entity: &pk_id_for_entity,
        changed_replay,
    });
    let full_write_surface = generates_standard_write_surface;
    let query_root = if queries_disabled {
        omitted_query_root
    } else {
        queries::root(
            &query_context,
            queries::RootInput {
                queries_struct: &queries_struct,
                aggregate_query_method: &aggregate_query_method,
                list_operation_description: &list_operation_description,
                list_query_skip: &list_query_skip,
                list_query_name: &list_query_name,
                list_requires_scopes: &list_requires_scopes,
                order_by_input: &order_by_input,
                list_scope_enforcement: &list_scope_enforcement,
                search_query_method: &search_query_method,
                keyset_graphql_method: &keyset_graphql_method,
                single_operation_description: &single_operation_description,
                single_query_skip: &single_query_skip,
                single_query_name: &single_query_name,
                single_read_requires_scopes: &single_read_requires_scopes,
                single_query_args: &single_query_args,
                single_read_scope_enforcement: &single_read_scope_enforcement,
                single_query_key_init: &single_query_key_init,
                federation_entity_resolvers: &federation_entity_resolvers,
                node_id_entity_resolver: &node_id_entity_resolver,
                full_write_surface,
            },
        )
    };
    let query_connection = queries::connection(
        &query_context,
        queries::ConnectionInput {
            edge_type_str: &edge_type_str,
            edge_type: &edge_type,
            connection_type_str: &connection_type_str,
            full_write_surface,
        },
    );

    crate::dependent_deletes::validate(input, !mutations_disabled && generates_public_update)?;

    // Generated GraphQL create, update and delete of a composite key (#1617):
    // the standard result type and mutation root over key-addressed resolvers.
    let composite_write_stubs = if composite_graphql_writes && !mutations_disabled {
        let key_arg_description = semantic_argument_description(&subscription_key_arg_name);
        let requote_set_clauses = composite_requote_set_clauses(backend, &backend_marker);
        let composite_key_argument = || mutations::update::CompositeKeyArgument {
            key_type: &key_type,
            key_arg_name: &subscription_key_arg_name,
            key_arg_description: &key_arg_description,
            update_client_supplied: &update_client_supplied,
            requote_set_clauses: &requote_set_clauses,
        };
        let (update_input_definition, update_method, _, update_adapter) =
            mutations::update::update(mutations::update::UpdateInput {
                update_input_str: &update_input_str,
                field_case_rule,
                graphql_update_input: &graphql_update_input,
                graphql_update_input_fields: &graphql_update_input_fields,
                update_input: &update_input,
                update_input_from_graphql_fields: &update_input_from_graphql_fields,
                update_operation_description: &update_operation_description,
                update_mutation_name: &update_mutation_name,
                update_requires_scopes: &update_requires_scopes,
                authenticated_directive: &authenticated_directive,
                id_arg_name: &id_arg_name,
                id_arg_description: &id_arg_description,
                pk_type: &pk_type,
                input_arg_name: &input_arg_name,
                input_arg_description: &input_arg_description,
                expected_version_param: &update_expected_version_param,
                result_type: &result_type,
                expected_version_binding: &update_expected_version_binding,
                update_scope_arguments: &update_scope_arguments,
                update_assurance: entity_meta.update_assurance.as_ref(),
                backend_marker: &backend_marker,
                struct_name,
                mutations_struct: &mutations_struct,
                input_checks: &graphql_input_checks(&update_input_checks),
                pk_bind_value: &pk_bind_value,
                update_assignments_shared_with_graphql,
                update_assignments_graphql_call: &update_assignments_graphql_call,
                updated_at_assignment: &graphql_updated_at,
                version_assignment: &graphql_version_assignment,
                has_managed_version: managed_version_field.is_some(),
                sql_table_name: &sql_table_name,
                notify_on_updated: &notify_on_updated_resolver,
                mutation_output_release: &mutation_output_release,
                update_many_operation_description: &update_many_operation_description,
                update_many_mutation_name: &update_many_mutation_name,
                update_many_requires_scopes: &update_many_requires_scopes,
                where_arg_name: &where_arg_name,
                where_arg_description: &where_arg_description,
                where_input: &where_input,
                update_many_result_type: &update_many_result_type,
                update_many_scope_arguments: &update_many_scope_arguments,
                notify_bulk_updated: &notify_bulk_updated,
                generates_public_update,
                transient_arg_name: transient_arg_name
                    .as_deref()
                    .filter(|_| update_has_transient),
                transient_argument: &update_transient_argument,
                transient_store: &update_transient_store,
                has_transient_input: update_has_transient,
                composite: Some(composite_key_argument()),
            });
        let update_adapter = if disabled_mutation_fields
            .iter()
            .any(|name| name == &update_mutation_name)
        {
            proc_macro2::TokenStream::new()
        } else {
            update_adapter
        };
        let (delete_graphql_method, delete_adapter) =
            mutations::delete::single(mutations::delete::SingleInput {
                dependent_deletes: false,
                delete_operation_description: &delete_operation_description,
                delete_mutation_name: &delete_mutation_name,
                delete_requires_scopes: &delete_requires_scopes,
                authenticated_directive: &authenticated_directive,
                id_arg_name: &id_arg_name,
                id_arg_description: &id_arg_description,
                pk_type: &pk_type,
                expected_version_param: &delete_expected_version_param,
                result_type: &result_type,
                expected_version_binding: &delete_expected_version_binding,
                delete_scope_arguments: &delete_scope_arguments,
                backend_marker: &backend_marker,
                struct_name,
                pk_bind_value: &pk_bind_value,
                has_managed_version: managed_version_field.is_some(),
                sql_table_name: &sql_table_name,
                notify_on_deleted: &notify_on_deleted_resolver,
                transient_arg_name: transient_arg_name
                    .as_deref()
                    .filter(|_| delete_has_transient),
                transient_argument: &delete_transient_argument,
                transient_store: &delete_transient_store,
                has_transient_input: delete_has_transient,
                composite: Some(composite_key_argument()),
            });
        let delete_adapter = if disabled_mutation_fields
            .iter()
            .any(|name| name == &delete_mutation_name)
        {
            quote! {}
        } else {
            delete_adapter
        };
        let StandardMutationObjectsEmission {
            result_object,
            mutation_result_impl,
            mutation_root,
            ..
        } = emit_standard_mutation_objects(StandardMutationObjectsInput {
            mutations_disabled,
            result_type_str: &result_type_str,
            field_case_rule,
            result_type: &result_type,
            result_error_code_field: &result_error_code_field,
            entity_result_field_name: &entity_result_field_name,
            struct_name,
            changed_event_str: &changed_event_str,
            changed_event: &changed_event,
            change_kind_field_name: &change_kind_field_name,
            pk_type: &pk_type,
            source_entity_field_name: &source_entity_field_name,
            source_id_field_name: &source_id_field_name,
            result_error_code_none: &result_error_code_none,
            refusal_error_code: &refusal_error_code,
            result_error_code_from_graphql: &result_error_code_from_graphql,
            rejected_error_code: &rejected_error_code,
            result_error_code_get: &result_error_code_get,
            delete_many_result_type_str: &delete_many_result_type_str,
            delete_many_result_type: &delete_many_result_type,
            deleted_count_field_name: &deleted_count_field_name,
            update_many_result_type_str: &update_many_result_type_str,
            update_many_result_type: &update_many_result_type,
            affected_count_field_name: &affected_count_field_name,
            omitted_mutation_root: &omitted_mutation_root,
            delete_adapter: &delete_adapter,
            update_adapter: &update_adapter,
            mutations_struct: &mutations_struct,
            create_method: &create_method,
            upsert_graphql_method: &quote! {},
            update_method: &update_method,
            delete_graphql_method: &delete_graphql_method,
            update_many_method: &quote! {},
            delete_many_graphql_method: &quote! {},
        });
        quote! {
            #create_input_definition
            #update_input_definition
            #result_object
            #mutation_result_impl
            #mutation_root
        }
    } else {
        composite_write_stubs
    };
    if !full_write_surface {
        return Ok(emit_non_full_write_surface(NonFullWriteSurfaceInput {
            operation_metadata_impl: &operation_metadata_impl,
            struct_name,
            managed_version_helper_methods: &managed_version_helper_methods,
            key_type_definition: &key_type_definition,
            query_connection: &query_connection,
            search_connection_definitions: &search_connection_definitions,
            aggregate_definitions: &aggregate_definitions,
            authorized_keyset_definitions: &authorized_keyset_definitions,
            query_root: &query_root,
            key_condition_method: &key_condition_method,
            pool_type: &pool_type,
            where_input: &where_input,
            order_by_input: &order_by_input,
            backend_marker: &backend_marker,
            search_repository_method: &search_repository_method,
            keyset_repository_methods: &keyset_repository_methods,
            search_rebuild_methods: &search_rebuild_methods,
            read_repository_key_methods: &read_repository_key_methods,
            append_only_surface: &append_only_surface,
            retention_surface: &retention_surface,
            composite_mutation_surface: &composite_mutation_surface,
            set_delete_model_impl: &set_delete_model_impl,
            composite_write_stubs: &composite_write_stubs,
            readonly_composite_changed: &readonly_composite_changed,
            computed_field_invalidation_target: &computed_field_invalidation_target,
        }));
    }
    let (update_input_definition, update_method, update_many_method, update_adapter) =
        mutations::update::update(mutations::update::UpdateInput {
            update_input_str: &update_input_str,
            field_case_rule,
            graphql_update_input: &graphql_update_input,
            graphql_update_input_fields: &graphql_update_input_fields,
            update_input: &update_input,
            update_input_from_graphql_fields: &update_input_from_graphql_fields,
            update_operation_description: &update_operation_description,
            update_mutation_name: &update_mutation_name,
            update_requires_scopes: &update_requires_scopes,
            authenticated_directive: &authenticated_directive,
            id_arg_name: &id_arg_name,
            id_arg_description: &id_arg_description,
            pk_type: &pk_type,
            input_arg_name: &input_arg_name,
            input_arg_description: &input_arg_description,
            expected_version_param: &update_expected_version_param,
            result_type: &result_type,
            expected_version_binding: &update_expected_version_binding,
            update_scope_arguments: &update_scope_arguments,
            update_assurance: entity_meta.update_assurance.as_ref(),
            backend_marker: &backend_marker,
            struct_name,
            mutations_struct: &mutations_struct,
            input_checks: &graphql_input_checks(&update_input_checks),
            pk_bind_value: &pk_bind_value,
            update_assignments_shared_with_graphql,
            update_assignments_graphql_call: &update_assignments_graphql_call,
            updated_at_assignment: &graphql_updated_at,
            version_assignment: &graphql_version_assignment,
            has_managed_version: managed_version_field.is_some(),
            sql_table_name: &sql_table_name,
            notify_on_updated: &notify_on_updated_resolver,
            mutation_output_release: &mutation_output_release,
            update_many_operation_description: &update_many_operation_description,
            update_many_mutation_name: &update_many_mutation_name,
            update_many_requires_scopes: &update_many_requires_scopes,
            where_arg_name: &where_arg_name,
            where_arg_description: &where_arg_description,
            where_input: &where_input,
            update_many_result_type: &update_many_result_type,
            update_many_scope_arguments: &update_many_scope_arguments,
            notify_bulk_updated: &notify_bulk_updated,
            generates_public_update: !mutations_disabled && generates_public_update,
            transient_arg_name: transient_arg_name
                .as_deref()
                .filter(|_| update_has_transient),
            transient_argument: &update_transient_argument,
            transient_store: &update_transient_store,
            has_transient_input: update_has_transient,
            composite: None,
        });

    let update_adapter = if disabled_mutation_fields
        .iter()
        .any(|name| name == &update_mutation_name)
    {
        proc_macro2::TokenStream::new()
    } else {
        update_adapter
    };

    let (delete_graphql_method, delete_adapter) =
        mutations::delete::single(mutations::delete::SingleInput {
            dependent_deletes: entity_meta.dependent_deletes,
            delete_operation_description: &delete_operation_description,
            delete_mutation_name: &delete_mutation_name,
            delete_requires_scopes: &delete_requires_scopes,
            authenticated_directive: &authenticated_directive,
            id_arg_name: &id_arg_name,
            id_arg_description: &id_arg_description,
            pk_type: &pk_type,
            expected_version_param: &delete_expected_version_param,
            result_type: &result_type,
            expected_version_binding: &delete_expected_version_binding,
            delete_scope_arguments: &delete_scope_arguments,
            backend_marker: &backend_marker,
            struct_name,
            pk_bind_value: &pk_bind_value,
            has_managed_version: managed_version_field.is_some(),
            sql_table_name: &sql_table_name,
            notify_on_deleted: &notify_on_deleted_resolver,
            transient_arg_name: transient_arg_name
                .as_deref()
                .filter(|_| delete_has_transient),
            transient_argument: &delete_transient_argument,
            transient_store: &delete_transient_store,
            has_transient_input: delete_has_transient,
            composite: None,
        });
    let delete_adapter = if disabled_mutation_fields
        .iter()
        .any(|name| name == &delete_mutation_name)
    {
        quote! {}
    } else {
        delete_adapter
    };
    let dependent_deletes_impl = crate::dependent_deletes::emit(
        input,
        crate::dependent_deletes::EmitInput {
            mutations_struct: &mutations_struct,
            delete_scope_arguments: &delete_scope_arguments,
            update_scope_arguments: &update_scope_arguments,
            principal_key_update_reset: &principal_key_update_reset,
            update_assignments_graphql_call: &update_assignments_graphql_call,
            updated_at_assignment: &graphql_updated_at,
            version_assignment: &graphql_version_assignment,
            has_notify_handler,
            notify_on_deleted: &notify_on_deleted,
            notify_on_updated: &notify_on_updated,
            update_transient_arg_name: transient_arg_name
                .as_deref()
                .filter(|_| update_has_transient),
        },
    )?;
    let delete_many_graphql_method = mutations::delete::bulk(mutations::delete::BulkInput {
        delete_many_operation_description: &delete_many_operation_description,
        delete_many_mutation_name: &delete_many_mutation_name,
        delete_many_requires_scopes: &delete_many_requires_scopes,
        authenticated_directive: &authenticated_directive,
        where_arg_name: &where_arg_name,
        where_arg_description: &where_arg_description,
        where_input: &where_input,
        delete_many_result_type: &delete_many_result_type,
        reject_unplanned_delete_effects: &reject_unplanned_delete_effects,
        delete_many_scope_arguments: &delete_many_scope_arguments,
        backend_marker: &backend_marker,
        struct_name,
        notify_bulk_deleted: &notify_bulk_deleted,
    });

    let StandardMutationObjectsEmission {
        result_object,
        changed_event_object,
        mutation_result_impl,
        bulk_results,
        mutation_root,
    } = emit_standard_mutation_objects(StandardMutationObjectsInput {
        mutations_disabled,
        result_type_str: &result_type_str,
        field_case_rule,
        result_type: &result_type,
        result_error_code_field: &result_error_code_field,
        entity_result_field_name: &entity_result_field_name,
        struct_name,
        changed_event_str: &changed_event_str,
        changed_event: &changed_event,
        change_kind_field_name: &change_kind_field_name,
        pk_type: &pk_type,
        source_entity_field_name: &source_entity_field_name,
        source_id_field_name: &source_id_field_name,
        result_error_code_none: &result_error_code_none,
        refusal_error_code: &refusal_error_code,
        result_error_code_from_graphql: &result_error_code_from_graphql,
        rejected_error_code: &rejected_error_code,
        result_error_code_get: &result_error_code_get,
        delete_many_result_type_str: &delete_many_result_type_str,
        delete_many_result_type: &delete_many_result_type,
        deleted_count_field_name: &deleted_count_field_name,
        update_many_result_type_str: &update_many_result_type_str,
        update_many_result_type: &update_many_result_type,
        affected_count_field_name: &affected_count_field_name,
        omitted_mutation_root: &omitted_mutation_root,
        delete_adapter: &delete_adapter,
        update_adapter: &update_adapter,
        mutations_struct: &mutations_struct,
        create_method: &create_method,
        upsert_graphql_method: &upsert_graphql_method,
        update_method: &update_method,
        delete_graphql_method: &delete_graphql_method,
        update_many_method: &update_many_method,
        delete_many_graphql_method: &delete_many_graphql_method,
    });

    Ok(emit_standard_write_surface(StandardWriteSurfaceInput {
        backend,
        sql_table_name: &sql_table_name,
        pk_column,
        select_columns_sql: &select_columns_sql,
        managed_version_column,
        operation_metadata_impl: &operation_metadata_impl,
        key_type_definition: &key_type_definition,
        query_connection: &query_connection,
        search_connection_definitions: &search_connection_definitions,
        create_input: &create_input,
        create_input_fields: &create_input_fields,
        update_input: &update_input,
        update_input_fields: &update_input_fields,
        update_assignment_helpers: &update_assignment_helpers,
        create_input_definition: &create_input_definition,
        nested_child_definition: &nested_child_definition,
        shared_create_field_descriptor: &shared_create_field_descriptor,
        update_input_definition: &update_input_definition,
        result_object: &result_object,
        mutation_result_impl: &mutation_result_impl,
        upsert_result_definition: &upsert_result_definition,
        principal_key_assertions: &principal_key_assertions,
        changed_event_object: &changed_event_object,
        changed_frame_object: &changed_frame_object,
        bulk_results: &bulk_results,
        aggregate_definitions: &aggregate_definitions,
        authorized_keyset_definitions: &authorized_keyset_definitions,
        query_root: &query_root,
        mutation_root: &mutation_root,
        generated_subscription_surface: &generated_subscription_surface,
        computed_field_invalidation_target: &computed_field_invalidation_target,
        struct_name,
        key_condition_method: &key_condition_method,
        backend_marker: &backend_marker,
        changed_event: &changed_event,
        pk_field: &pk_field,
        subscription_key_method: &subscription_key_method,
        propagated_subscription_emitter: &propagated_subscription_emitter,
        generated_propagation_driver: &generated_propagation_driver,
        has_search_write_maintenance,
        has_propagation,
        is_repository_entity,
        changed_replay,
        changed_companions: &entity_meta.changed_companions,
        pk_id_for_entity: &pk_id_for_entity,
        entity_name_lit: &entity_name_lit,
        pk_type_ty: &pk_type_ty,
        pk_bind_value_ref: &pk_bind_value_ref,
        upsert_helper_methods: &upsert_helper_methods,
        cas_helper_methods: &cas_helper_methods,
        where_input: &where_input,
        upsert_repository_method: &upsert_repository_method,
        single_bounded_repository_methods: &single_bounded_repository_methods,
        pool_type: &pool_type,
        order_by_input: &order_by_input,
        search_repository_method: &search_repository_method,
        keyset_repository_methods: &keyset_repository_methods,
        search_rebuild_methods: &search_rebuild_methods,
        read_repository_key_methods: &read_repository_key_methods,
        searchable_field_match: &searchable_field_match,
        insert_sql: &insert_sql,
        create_mutation_field_literals: &create_mutation_field_literals,
        managed_version_column_option: &managed_version_column_option,
        has_notify_handler,
        mssql_identity_pk,
        pk_id_for_ref: &pk_id_for_ref,
        created_pk_init: &created_pk_init,
        prepend_pk_bind: &prepend_pk_bind,
        insert_binds_repo: &insert_binds_repo,
        repository_create_temporal_checks: &repository_create_temporal_checks,
        update_input_checks: &update_input_checks,
        update_client_supplied: &update_client_supplied,
        principal_key_update_reset: &principal_key_update_reset,
        update_assignments_repo_call: &update_assignments_repo_call,
        repository_updated_at: &repository_updated_at,
        repository_version_assignment: &repository_version_assignment,
        upsert_trait_impl: &upsert_trait_impl,
        single_bounded_trait_impls: &single_bounded_trait_impls,
        set_delete_model_impl: &set_delete_model_impl,
        retention_surface: &retention_surface,
        cas_trait_impl: &cas_trait_impl,
        keyset_trait_impl: &keyset_trait_impl,
        managed_version_helper_methods: &managed_version_helper_methods,
        dependent_deletes_impl: &dependent_deletes_impl,
    }))
}
