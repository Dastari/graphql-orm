use super::authorization::{
    FixedOperationAuthorization, ScopeTemplateArgumentSpec, TRAVERSAL_READ_CATEGORIES,
    scope_enforcement_tokens,
};
use super::primary_key::PrimaryKeyField;
use super::queries;
use crate::backend::BackendKind;
use crate::entity::{EntityMetadata, parse_field_metadata};
use crate::naming::{
    GraphqlNameCase, apply_graphql_case, graphql_field_name, selected_field_case_rule,
};
use quote::quote;
use std::collections::HashMap;
use syn::Field;

pub(super) fn generated_resolver_schema_signature(
    struct_name: &syn::Ident,
    fields: &syn::punctuated::Punctuated<Field, syn::token::Comma>,
    entity_meta: &crate::entity::EntityMetadata,
    backend: BackendKind,
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
    auto_generated_pk: bool,
) -> syn::Result<String> {
    let mut hidden = std::collections::HashSet::new();
    for field in fields {
        for pair in parse_field_metadata(field)?.relation_hidden_source_keys {
            hidden.insert(pair.from);
        }
    }
    let mut field_signatures = Vec::new();
    for field in fields {
        // The operations derive has already rejected non-named fields.
        let field_name = field.ident.as_ref().expect("named fields validated");
        let rust_name = field_name.to_string();
        let meta = parse_field_metadata(field)?;
        if hidden.contains(&rust_name) {
            let db = meta.db_column.as_deref().unwrap_or(&rust_name);
            let matches =
                |v: &str| v.eq_ignore_ascii_case(db) || v.eq_ignore_ascii_case(&rust_name);
            if entity_meta.keyset.as_deref().is_some_and(|k| {
                k.split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(matches)
            }) || entity_meta
                .upsert
                .as_ref()
                .is_some_and(|u| u.columns.iter().any(|n| matches(n)))
                || entity_meta
                    .upsert_bound_keys
                    .iter()
                    .any(|k| matches(&k.field))
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "hidden_source_key cannot participate in a cursor or upsert key",
                ));
            }
            continue;
        }
        let graphql_name =
            graphql_field_name(&meta, &rust_name, graphql_rename_fields, serde_rename_all);
        let field_type = &field.ty;
        let rust_type = quote! { #field_type }.to_string();
        let is_timestamp = meta.timestamp_behavior(&rust_name).exclude_input;
        let create_visible = !meta.is_relation
            && !meta.skip_db
            && (!meta.is_primary_key || !auto_generated_pk)
            && !is_timestamp
            && meta.write
            && (!meta.skip_input || meta.input_only);
        let update_visible = !meta.is_relation
            && !meta.skip_db
            && !meta.is_primary_key
            && !is_timestamp
            && meta.write
            && (!meta.skip_input || meta.input_only);
        let output_visible = meta.graphql_readable();
        let search = meta
            .search
            .as_ref()
            .map(|search| format!("{}:{:?}:{:?}", search.weight, search.alias, search.policy));
        let search_json = meta
            .search_json
            .iter()
            .map(|search| format!("{}:{}:{:?}", search.path, search.weight, search.policy))
            .collect::<Vec<_>>();
        let search_relation = meta.search_relation.as_ref().map(|search| {
            format!(
                "{:?}:{}:{}:{:?}:{}",
                search.fields,
                search.weight,
                search.max_items,
                search.policy,
                search.propagate_change
            )
        });
        let mut field_signature = format!(
            concat!(
                "field graphql={:?} rust={:?} type={:?}",
                " output={} create={} update={}",
                " relation={} relation_target={:?} relation_multiple={} persisted={}",
                " primary_key={} private={} sensitive={} json={} spatial={}",
                " filter={} filterable={:?} order={} sortable={} subscribe={}",
                " read_policy={:?} write_policy={:?}",
                " search={:?} search_json={:?}",
                " search_relation={:?}"
            ),
            graphql_name,
            rust_name,
            rust_type,
            output_visible,
            create_visible,
            update_visible,
            meta.is_relation,
            meta.relation_target,
            meta.relation_multiple,
            !meta.skip_db,
            meta.is_primary_key,
            meta.is_private,
            meta.sensitive,
            meta.is_json_field,
            meta.spatial.is_some(),
            meta.filter,
            meta.filterable,
            meta.order,
            meta.sortable,
            meta.subscribe,
            meta.read_policy,
            meta.write_policy,
            search,
            search_json,
            search_relation,
        );
        // Only when declared, so other signatures keep their text.
        if meta.enum_text {
            field_signature.push_str(" enum_text=true");
        }
        field_signatures.push(field_signature);
    }
    field_signatures.sort();

    let mut signature = format!(
        concat!(
            "entity={:?}\nbackend={:?}\ntable={:?}\nplural={:?}\n",
            "schema_policy={:?}\nauth={:?}\nappend_only={}\n",
            "keyset={:?}\nupsert={:?}\nsearch={}\nfield_case={:?}\n"
        ),
        struct_name.to_string(),
        backend.name(),
        entity_meta.table_name.as_deref().unwrap_or("unknown"),
        entity_meta
            .plural_name
            .as_ref()
            .map(syn::LitStr::value)
            .unwrap_or_else(|| format!("{}s", struct_name)),
        entity_meta.schema_policy,
        entity_meta.auth,
        entity_meta.append_only,
        entity_meta.keyset,
        // Keep source locations out of the resolver signature.
        entity_meta.upsert.as_ref().map(|target| &target.columns),
        entity_meta.search.is_some(),
        selected_field_case_rule(),
    );
    if let Some(shapes) = &entity_meta.query_shapes {
        signature.push_str(&format!("query_shapes={shapes:?}\n"));
    }
    if let Some(shapes) = &entity_meta.mutation_shapes {
        signature.push_str(&format!("mutation_shapes={shapes:?}\n"));
    }
    // Only an entity declaring these records them, so every other
    // fingerprint is unchanged (#908).
    for key in &entity_meta.upsert_bound_keys {
        signature.push_str(&format!("upsert_bound_key={:?}\n", key.field));
    }
    if let Some(transient) = &entity_meta.transient_input {
        if transient.prepare_create.is_some() {
            signature.push_str("prepare_create=true\n");
        }
        let ty = &transient.ty;
        if transient.on.is_upsert_only() {
            signature.push_str(&format!(
                "transient_input={:?} name={:?} required={} max_bytes={} max_nodes={}\n",
                quote!(#ty).to_string(),
                transient.name,
                transient.required,
                transient.max_bytes,
                transient.max_nodes
            ));
        } else {
            let on = transient.on.canonical_list().join(",");
            signature.push_str(&format!(
                "transient_input={:?} on={:?} name={:?} required={} max_bytes={} max_nodes={}\n",
                quote!(#ty).to_string(),
                on,
                transient.name,
                transient.required,
                transient.max_bytes,
                transient.max_nodes
            ));
        }
    }
    if entity_meta.delete_expected_version_required.is_some() {
        signature.push_str("delete_expected_version=required\n");
    }
    if entity_meta.upsert_acknowledge.is_some() {
        signature.push_str("upsert_acknowledge=true\n");
    }
    if let Some(receipt) = &entity_meta.create_receipt {
        if entity_meta.external_create_receipt {
            signature.push_str("external_");
        }
        signature.push_str(&format!("create_receipt={}\n", quote!(#receipt)));
    }
    if entity_meta.create_acknowledge.is_some() {
        signature.push_str("create_acknowledge=true\n");
    }
    if entity_meta
        .queries
        .as_ref()
        .is_some_and(|setting| !setting.value)
    {
        signature.push_str("queries=false\n");
    }
    if entity_meta
        .mutations
        .as_ref()
        .is_some_and(|setting| !setting.value)
    {
        signature.push_str("mutations=false\n");
    }
    if entity_meta
        .subscriptions
        .as_ref()
        .is_some_and(|setting| !setting.value)
    {
        signature.push_str("subscriptions=false\n");
    }
    for field in field_signatures {
        signature.push_str(&field);
        signature.push('\n');
    }
    Ok(signature)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_generated_write_config(
    struct_name: &syn::Ident,
    backend_marker: &proc_macro2::TokenStream,
    resolver_auth_mode: &proc_macro2::TokenStream,
    write_key_for_entity: &proc_macro2::TokenStream,
    upsert_lookup_impl: &proc_macro2::TokenStream,
    create_mutation_name: &str,
    create_scopes: &proc_macro2::TokenStream,
    upsert_mutation_name: &str,
    upsert_scopes: &proc_macro2::TokenStream,
    update_mutation_name: &str,
    update_scopes: &proc_macro2::TokenStream,
    update_many_mutation_name: &str,
    update_many_scopes: &proc_macro2::TokenStream,
    delete_mutation_name: &str,
    delete_scopes: &proc_macro2::TokenStream,
    delete_many_mutation_name: &str,
    delete_many_scopes: &proc_macro2::TokenStream,
    requires_entity_policy: bool,
    has_propagation: bool,
    changed_companions: &[(syn::Path, proc_macro2::Span)],
) -> proc_macro2::TokenStream {
    // The entity's generated write configuration: what request admission
    // reads instead of taking it from each resolver.
    {
        let operation = |kind: &str, field_name: &str, scopes: &proc_macro2::TokenStream| {
            let kind = quote::format_ident!("{}", kind);
            quote! {
                ::graphql_orm::graphql::orm::GeneratedWriteKind::#kind => {
                    ::std::option::Option::Some(
                        ::graphql_orm::graphql::orm::GeneratedWriteOperation::__new(
                            #field_name,
                            #resolver_auth_mode,
                            #scopes,
                        ),
                    )
                }
            }
        };
        let operations = [
            operation("Create", create_mutation_name, create_scopes),
            // An entity admits an upsert only where it generates the root,
            // and with it the lookup target admission runs.
            if upsert_lookup_impl.is_empty() {
                quote! {
                    ::graphql_orm::graphql::orm::GeneratedWriteKind::Upsert => {
                        ::std::option::Option::None
                    }
                }
            } else {
                operation("Upsert", upsert_mutation_name, upsert_scopes)
            },
            operation("Update", update_mutation_name, update_scopes),
            operation("UpdateMany", update_many_mutation_name, update_many_scopes),
            operation("Delete", delete_mutation_name, delete_scopes),
            operation("DeleteMany", delete_many_mutation_name, delete_many_scopes),
        ];
        // Composite-key GraphQL writes refuse a database without an entity
        // policy provider, as composite repository writes do (#1617).
        let requires_entity_policy = requires_entity_policy.then(|| {
            quote! {
                const __GOM_REQUIRES_ENTITY_POLICY: bool = true;
            }
        });
        // Committed relation transitions (#255): record each write before
        // its `After` hooks run.
        let queue_request = has_propagation.then(|| quote! {
            fn __gom_queue_request<'a>(
                request: &'a ::graphql_orm::async_graphql::Context<'_>,
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                before: ::std::option::Option<&'a Self>,
                entity: &'a Self,
                columns: ::std::option::Option<&'a [&'static str]>,
            ) -> impl ::std::future::Future<Output = ::graphql_orm::Result<bool>> + Send + 'a {
                async move {
                    Self::__gom_queue_changed_event_with_before(hook_ctx, action, before, entity, columns, ::std::option::Option::Some(request)).await?;
                    ::std::result::Result::Ok(true)
                }
            }
        });
        let record_source = has_propagation.then(|| {
            quote! {
                Self::__gom_record_relation_write(hook_ctx, action, before, after)?;
            }
        });
        let record_companions = changed_companions.iter().map(|(projection, _)| quote! {
            ::graphql_orm::__private::repository_write::__record_companion_write::<Self, #projection, #backend_marker>(
                hook_ctx, action, before, after, changed_columns,
            )?;
        });
        let note_relation_write = (has_propagation || !changed_companions.is_empty()).then(|| {
            quote! {
                #[allow(unused_variables)]
                fn __gom_note_relation_write(
                    hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                    action: ::graphql_orm::graphql::orm::ChangeAction,
                    before: ::std::option::Option<&Self>,
                    after: ::std::option::Option<&Self>,
                    changed_columns: ::std::option::Option<&[&'static str]>,
                ) -> ::graphql_orm::Result<()> {
                    #record_source
                    #(#record_companions)*
                    ::std::result::Result::Ok(())
                }
            }
        });
        quote! {
            impl ::graphql_orm::graphql::orm::GeneratedWriteConfig for #struct_name {
                type Backend = #backend_marker;
                #requires_entity_policy
                #note_relation_write
                #queue_request

                fn __gom_write_operation(
                    kind: ::graphql_orm::graphql::orm::GeneratedWriteKind,
                ) -> ::std::option::Option<::graphql_orm::graphql::orm::GeneratedWriteOperation> {
                    match kind {
                        #(#operations)*
                    }
                }

                fn __gom_write_key(&self) -> ::std::string::String {
                    let entity = self;
                    #write_key_for_entity
                }
            }
        }
    }
}

pub(super) struct MetadataAndFederationInput<'a> {
    pub(super) backend: BackendKind,
    pub(super) entity_meta: &'a EntityMetadata,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) entity_name_lit: &'a str,
    pub(super) table_name: &'a str,
    pub(super) resolver_schema_signature: &'a str,
    pub(super) fields: &'a syn::punctuated::Punctuated<Field, syn::token::Comma>,
    pub(super) graphql_rename_fields: Option<&'a str>,
    pub(super) serde_rename_all: Option<&'a str>,
    pub(super) argument_case: GraphqlNameCase,
    pub(super) primary_key_fields: &'a [PrimaryKeyField],
    pub(super) first_primary_key: &'a PrimaryKeyField,
    pub(super) has_composite_primary_key: bool,
    /// Generated GraphQL create, update and delete of a composite key (#1617).
    pub(super) composite_graphql_writes: bool,
    pub(super) id_arg_name: &'a str,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) query_resolver_auth_mode: &'a proc_macro2::TokenStream,
    pub(super) operation_authorizations: &'a HashMap<String, FixedOperationAuthorization>,
    pub(super) queries_disabled: bool,
    pub(super) mutations_disabled: bool,
    pub(super) subscriptions_disabled: bool,
    pub(super) backend_writable: bool,
    pub(super) schema_policy_read_only: bool,
    pub(super) has_search: bool,
    pub(super) keyset_parts: Option<&'a [queries::KeysetPart]>,
    pub(super) generates_public_create: bool,
    pub(super) generates_public_upsert: bool,
    pub(super) generates_public_update: bool,
    pub(super) emits_write_placeholder: bool,
    pub(super) emits_append_only_write_placeholder: bool,
    pub(super) write_placeholder_field: &'a str,
    pub(super) write_placeholder_description: &'a str,
    pub(super) list_query_name: &'a str,
    pub(super) list_operation_description: &'a str,
    pub(super) connection_type: &'a syn::Ident,
    pub(super) list_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) aggregate_query_name: &'a str,
    pub(super) aggregate_operation_description: &'a str,
    pub(super) aggregate_row_type: &'a proc_macro2::TokenStream,
    pub(super) aggregate_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) search_query_name: &'a str,
    pub(super) search_operation_description: &'a str,
    pub(super) search_connection_type: &'a syn::Ident,
    pub(super) search_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) keyset_query_name: &'a str,
    pub(super) keyset_operation_description: &'a str,
    pub(super) keyset_list_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) scan_query_name: &'a str,
    pub(super) scan_operation_description: &'a str,
    pub(super) scan_connection_type: &'a syn::Ident,
    pub(super) single_query_name: &'a str,
    pub(super) single_operation_description: &'a str,
    pub(super) single_read_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) create_mutation_name: &'a str,
    pub(super) create_operation_description: &'a str,
    pub(super) create_result_type: &'a syn::Ident,
    pub(super) result_type: &'a syn::Ident,
    pub(super) create_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) subscription_name: &'a str,
    pub(super) subscription_operation_description: &'a str,
    pub(super) changed_payload_type: &'a proc_macro2::TokenStream,
    pub(super) subscription_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) upsert_mutation_name: &'a str,
    pub(super) upsert_operation_description: &'a str,
    pub(super) upsert_result_type: &'a syn::Ident,
    pub(super) upsert_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) update_mutation_name: &'a str,
    pub(super) update_operation_description: &'a str,
    pub(super) update_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) update_many_mutation_name: &'a str,
    pub(super) update_many_operation_description: &'a str,
    pub(super) update_many_result_type: &'a syn::Ident,
    pub(super) update_many_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) delete_mutation_name: &'a str,
    pub(super) delete_operation_description: &'a str,
    pub(super) delete_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) delete_many_mutation_name: &'a str,
    pub(super) delete_many_operation_description: &'a str,
    pub(super) delete_many_result_type: &'a syn::Ident,
    pub(super) delete_many_operation_authorization: &'a proc_macro2::TokenStream,
    pub(super) generated_write_config: &'a proc_macro2::TokenStream,
    pub(super) upsert_lookup_impl: &'a proc_macro2::TokenStream,
}

pub(super) struct MetadataAndFederationEmission {
    pub(super) federation_entity_resolvers: proc_macro2::TokenStream,
    pub(super) node_id_entity_resolver: proc_macro2::TokenStream,
    pub(super) disabled_mutation_fields: Vec<String>,
    pub(super) operation_metadata_impl: proc_macro2::TokenStream,
}

pub(super) fn emit_operation_metadata_and_federation(
    args: MetadataAndFederationInput<'_>,
) -> syn::Result<MetadataAndFederationEmission> {
    let MetadataAndFederationInput {
        backend,
        entity_meta,
        struct_name,
        entity_name_lit,
        table_name,
        resolver_schema_signature,
        fields,
        graphql_rename_fields,
        serde_rename_all,
        argument_case,
        primary_key_fields,
        first_primary_key,
        has_composite_primary_key,
        composite_graphql_writes,
        id_arg_name,
        backend_marker,
        query_resolver_auth_mode,
        operation_authorizations,
        queries_disabled,
        mutations_disabled,
        subscriptions_disabled,
        backend_writable,
        schema_policy_read_only,
        has_search,
        keyset_parts,
        generates_public_create,
        generates_public_upsert,
        generates_public_update,
        emits_write_placeholder,
        emits_append_only_write_placeholder,
        write_placeholder_field,
        write_placeholder_description,
        list_query_name,
        list_operation_description,
        connection_type,
        list_operation_authorization,
        aggregate_query_name,
        aggregate_operation_description,
        aggregate_row_type,
        aggregate_operation_authorization,
        search_query_name,
        search_operation_description,
        search_connection_type,
        search_operation_authorization,
        keyset_query_name,
        keyset_operation_description,
        keyset_list_operation_authorization,
        scan_query_name,
        scan_operation_description,
        scan_connection_type,
        single_query_name,
        single_operation_description,
        single_read_operation_authorization,
        create_mutation_name,
        create_operation_description,
        create_result_type,
        result_type,
        create_operation_authorization,
        subscription_name,
        subscription_operation_description,
        changed_payload_type,
        subscription_operation_authorization,
        upsert_mutation_name,
        upsert_operation_description,
        upsert_result_type,
        upsert_operation_authorization,
        update_mutation_name,
        update_operation_description,
        update_operation_authorization,
        update_many_mutation_name,
        update_many_operation_description,
        update_many_result_type,
        update_many_operation_authorization,
        delete_mutation_name,
        delete_operation_description,
        delete_operation_authorization,
        delete_many_mutation_name,
        delete_many_operation_description,
        delete_many_result_type,
        delete_many_operation_authorization,
        generated_write_config,
        upsert_lookup_impl,
    } = args;
    let query_shape_enabled = |shape: &str| {
        entity_meta
            .query_shapes
            .as_ref()
            .is_none_or(|shapes| shapes.iter().any(|selected| selected == shape))
    };
    let backend_name = backend.name();
    let entity_identity = match entity_meta.stable_type_id.as_ref() {
        Some(identity) => quote! { #identity },
        None => quote! { concat!(module_path!(), "::", stringify!(#struct_name)) },
    };
    // Argument lists are read from the resolver signatures after expansion;
    // see `catalog_arguments`. Descriptors name only their root coordinate.
    use crate::catalog_arguments::{RootKind, placeholder as root_arguments};
    // Every generated root field, recorded as its descriptor is built, for
    // the `schema_roots!` collision check against handwritten roots.
    let generated_root_fields = ::std::cell::RefCell::new(Vec::<(RootKind, String)>::new());
    let descriptor = |kind: RootKind,
                      category: proc_macro2::TokenStream,
                      field_name: &str,
                      description: &str,
                      rust_result_type: proc_macro2::TokenStream,
                      catalogue_result_type: Option<proc_macro2::TokenStream>,
                      operation_authorization: &proc_macro2::TokenStream| {
        let kind_tokens = match kind {
            RootKind::Query => quote! { ::graphql_orm::graphql::orm::GraphqlOperationKind::Query },
            RootKind::Mutation => {
                quote! { ::graphql_orm::graphql::orm::GraphqlOperationKind::Mutation }
            }
            RootKind::Subscription => {
                quote! { ::graphql_orm::graphql::orm::GraphqlOperationKind::Subscription }
            }
        };
        generated_root_fields
            .borrow_mut()
            .push((kind, field_name.to_owned()));
        let arguments = root_arguments(kind, field_name);
        // Keep the published catalogue spelling independent of Rust path qualification.
        let catalogue_result_type = catalogue_result_type.as_ref().unwrap_or(&rust_result_type);
        quote! {
            ::graphql_orm::graphql::orm::GeneratedGraphqlOperationDescriptor::generated_with_authorization_and_description(
                #entity_identity,
                stringify!(#struct_name),
                #table_name,
                #backend_name,
                #kind_tokens,
                #category,
                #field_name,
                #description,
                #arguments,
                stringify!(#catalogue_result_type),
                <#rust_result_type as ::graphql_orm::async_graphql::OutputType>
                    ::qualified_type_name(),
                #resolver_schema_signature,
                #operation_authorization,
            ).with_diagnostic_rust_type(concat!(module_path!(), "::", stringify!(#struct_name)))
        }
    };
    let with_query_shape = |descriptor: proc_macro2::TokenStream,
                            shape: proc_macro2::TokenStream| {
        quote! { #descriptor.with_query_shape(#shape) }
    };
    let ai_mutation_policy =
        |category: &str| match entity_meta.ai_mutations.get(category).map(String::as_str) {
            Some("automatic") => quote! {
                ::graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic
            },
            Some("approval_required") => quote! {
                ::graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired
            },
            Some("prohibited") | None => quote! {
                ::graphql_orm::graphql::orm::AiMutationExecutionPolicy::Prohibited
            },
            Some(_) => unreachable!("entity parser validates AI mutation policies"),
        };
    let mutation_descriptor =
        |category: proc_macro2::TokenStream,
         category_name: &str,
         field_name: &str,
         description: &str,
         rust_result_type: proc_macro2::TokenStream,
         operation_authorization: &proc_macro2::TokenStream| {
            let policy = ai_mutation_policy(category_name);
            generated_root_fields
                .borrow_mut()
                .push((RootKind::Mutation, field_name.to_owned()));
            let arguments = root_arguments(RootKind::Mutation, field_name);
            quote! {
                ::graphql_orm::graphql::orm::GeneratedGraphqlOperationDescriptor::generated_with_authorization_description_and_ai_policy(
                    #entity_identity,
                    stringify!(#struct_name),
                    #table_name,
                    #backend_name,
                    ::graphql_orm::graphql::orm::GraphqlOperationKind::Mutation,
                    #category,
                    #field_name,
                    #description,
                    #arguments,
                    stringify!(#rust_result_type),
                    <#rust_result_type as ::graphql_orm::async_graphql::OutputType>
                        ::qualified_type_name(),
                    #resolver_schema_signature,
                    #operation_authorization,
                    #policy,
                ).with_diagnostic_rust_type(concat!(module_path!(), "::", stringify!(#struct_name)))
            }
        };

    let mut operation_descriptors = Vec::new();
    if !queries_disabled {
        operation_descriptors.push(with_query_shape(
            descriptor(
                RootKind::Query,
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::List },
                list_query_name,
                list_operation_description,
                quote! { #connection_type },
                None,
                list_operation_authorization,
            ),
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlQueryShape::List },
        ));
        if entity_meta.aggregate {
            operation_descriptors.push(with_query_shape(
                descriptor(
                    RootKind::Query,
                    quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Aggregate },
                    aggregate_query_name,
                    aggregate_operation_description,
                    quote! { ::std::vec::Vec<#aggregate_row_type> },
                    Some(quote! { Vec<#aggregate_row_type> }),
                    aggregate_operation_authorization,
                ),
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlQueryShape::Aggregate },
            ));
        }
        if has_search {
            operation_descriptors.push(with_query_shape(
                descriptor(
                    RootKind::Query,
                    quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Search },
                    search_query_name,
                    search_operation_description,
                    quote! { #search_connection_type },
                    None,
                    search_operation_authorization,
                ),
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlQueryShape::Search },
            ));
        }
        if keyset_parts.is_some() {
            operation_descriptors.push(with_query_shape(
                descriptor(
                    RootKind::Query,
                    quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::KeysetList },
                    keyset_query_name,
                    keyset_operation_description,
                    quote! { #connection_type },
                    None,
                    keyset_list_operation_authorization,
                ),
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlQueryShape::Keyset },
            ));
            operation_descriptors.push(with_query_shape(
                descriptor(
                    RootKind::Query,
                    quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::KeysetList },
                    scan_query_name,
                    scan_operation_description,
                    quote! { #scan_connection_type },
                    None,
                    keyset_list_operation_authorization,
                ),
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlQueryShape::Scan },
            ));
        }
        operation_descriptors.push(with_query_shape(
            descriptor(
                RootKind::Query,
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::SingleRead },
                single_query_name,
                single_operation_description,
                quote! { ::std::option::Option<#struct_name> },
                Some(quote! { Option<#struct_name> }),
                single_read_operation_authorization,
            ),
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlQueryShape::Single },
        ));
    }

    let create_descriptor = || {
        mutation_descriptor(
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Create },
            "create",
            create_mutation_name,
            create_operation_description,
            quote! { #create_result_type },
            create_operation_authorization,
        )
    };
    let subscription_descriptor = || {
        descriptor(
            RootKind::Subscription,
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Subscription },
            subscription_name,
            subscription_operation_description,
            quote! { #changed_payload_type },
            None,
            subscription_operation_authorization,
        )
    };

    let update_descriptor = || {
        let update_descriptor = mutation_descriptor(
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Update },
            "update",
            update_mutation_name,
            update_operation_description,
            quote! { #result_type },
            update_operation_authorization,
        );
        // Only an entity declaring a selector records one, so every other
        // descriptor and fingerprint is unchanged (#851).
        match entity_meta.update_assurance.as_ref() {
            Some(selector) => {
                let levels = &selector.levels;
                quote! { #update_descriptor.with_conditional_assurance(&[#(#levels),*]) }
            }
            None => update_descriptor,
        }
    };
    let delete_descriptor = || {
        mutation_descriptor(
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Delete },
            "delete",
            delete_mutation_name,
            delete_operation_description,
            quote! { #result_type },
            delete_operation_authorization,
        )
    };
    if !mutations_disabled && entity_meta.append_only {
        if generates_public_create {
            operation_descriptors.push(create_descriptor());
        }
    } else if !mutations_disabled && composite_graphql_writes {
        // Composite-key entities generate only key-addressed single-row writes.
        if generates_public_create {
            operation_descriptors.push(create_descriptor());
        }
        if generates_public_update {
            operation_descriptors.push(update_descriptor());
        }
        operation_descriptors.push(delete_descriptor());
    } else if !mutations_disabled
        && backend_writable
        && !schema_policy_read_only
        && !has_composite_primary_key
    {
        if generates_public_create {
            operation_descriptors.push(create_descriptor());
        }
        if generates_public_upsert {
            operation_descriptors.push(mutation_descriptor(
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Upsert },
                "upsert",
                upsert_mutation_name,
                upsert_operation_description,
                quote! { #upsert_result_type },
                upsert_operation_authorization,
            ));
        }
        if generates_public_update {
            operation_descriptors.push(update_descriptor());
            operation_descriptors.push(mutation_descriptor(
                quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::UpdateMany },
                "update_many",
                update_many_mutation_name,
                update_many_operation_description,
                quote! { #update_many_result_type },
                update_many_operation_authorization,
            ));
        }
        operation_descriptors.push(delete_descriptor());
        operation_descriptors.push(mutation_descriptor(
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::DeleteMany },
            "delete_many",
            delete_many_mutation_name,
            delete_many_operation_description,
            quote! { #delete_many_result_type },
            delete_many_operation_authorization,
        ));
    }
    if !subscriptions_disabled {
        operation_descriptors.push(subscription_descriptor());
    }
    if !mutations_disabled && (emits_write_placeholder || emits_append_only_write_placeholder) {
        operation_descriptors.push(mutation_descriptor(
            quote! { ::graphql_orm::graphql::orm::GeneratedGraphqlOperationCategory::Unavailable },
            "unavailable",
            write_placeholder_field,
            write_placeholder_description,
            quote! { bool },
            &quote! { ::graphql_orm::graphql::orm::GraphqlAuthorizationRequirement::unsatisfiable() },
        ));
    }

    // Federation entity keys are resolved here because the generated
    // `{Entity}Queries` object below is the only place an `#[graphql(entity)]`
    // resolver — and therefore a resolvable `@key` — can be emitted.
    let primary_key_rust_names = primary_key_fields
        .iter()
        .map(|field| field.rust_name.clone())
        .collect::<Vec<_>>();
    let federation_keys = crate::federation::resolve_federation_keys(
        struct_name,
        entity_meta,
        fields,
        graphql_rename_fields,
        serde_rename_all,
        backend,
        &primary_key_rust_names,
    )?;
    let single_read_argument_names = if has_composite_primary_key {
        primary_key_fields
            .iter()
            .map(|field| {
                (
                    field.rust_name.clone(),
                    apply_graphql_case(&field.graphql_name, argument_case),
                )
            })
            .collect::<Vec<_>>()
    } else {
        vec![(first_primary_key.rust_name.clone(), id_arg_name.to_owned())]
    };
    let federation_scope_enforcements = federation_keys
        .iter()
        .map(|key| {
            let arguments =
                crate::federation::scope_template_aliases(key, &single_read_argument_names)
                    .into_iter()
                    .map(|(graphql_name, rust_ident, rust_type)| {
                        ScopeTemplateArgumentSpec::scalar(graphql_name, rust_ident, rust_type)
                    })
                    .collect::<Vec<_>>();
            scope_enforcement_tokens(
                "single_read",
                operation_authorizations.get("single_read"),
                &arguments,
            )
        })
        .collect::<syn::Result<Vec<_>>>()?;
    let federation_entity_resolvers = crate::federation::federation_entity_resolver_tokens(
        struct_name,
        entity_name_lit,
        backend_marker,
        query_resolver_auth_mode,
        &federation_keys,
        &federation_scope_enforcements,
        single_query_name,
    );
    let node_id_entity_resolver = match crate::federation::resolve_node_id_parts(
        struct_name,
        entity_meta,
        primary_key_fields,
        backend,
    )? {
        Some(parts) => {
            let mut arguments = Vec::new();
            for (index, (field, part)) in primary_key_fields.iter().zip(&parts).enumerate() {
                let ident = crate::federation::node_id_part_ident(index);
                let mut names = vec![field.graphql_name.clone()];
                for (rust_name, argument_name) in &single_read_argument_names {
                    if rust_name == &field.rust_name && !names.contains(argument_name) {
                        names.push(argument_name.clone());
                    }
                }
                for name in names {
                    arguments.push(ScopeTemplateArgumentSpec::scalar(
                        name,
                        ident.clone(),
                        part.rust_type.clone(),
                    ));
                }
            }
            let scope_enforcement = scope_enforcement_tokens(
                "single_read",
                operation_authorizations.get("single_read"),
                &arguments,
            )?;
            crate::federation::node_id_entity_resolver_tokens(
                struct_name,
                entity_name_lit,
                backend_marker,
                query_resolver_auth_mode,
                &parts,
                &scope_enforcement,
                single_query_name,
            )
        }
        None => quote! {},
    };
    if let Some(shapes) = entity_meta.query_shapes.as_ref() {
        for shape in shapes {
            let available = match shape.as_str() {
                "keyset" | "scan" => keyset_parts.is_some(),
                "search" => has_search,
                "aggregate" => entity_meta.aggregate,
                _ => true,
            };
            if !available {
                return Err(syn::Error::new_spanned(
                    struct_name,
                    format!("query_shapes selects unavailable {shape} capability"),
                ));
            }
        }
    }
    let disabled_query_fields = [
        ("single", single_query_name),
        ("list", list_query_name),
        ("keyset", keyset_query_name),
        ("scan", scan_query_name),
        ("search", search_query_name),
        ("aggregate", aggregate_query_name),
    ]
    .into_iter()
    .filter(|(shape, _)| !query_shape_enabled(shape))
    .map(|(_, name)| name)
    .collect::<Vec<_>>();
    let query_shape_metadata_filter = if disabled_query_fields.is_empty() {
        quote! {}
    } else {
        quote! {
            operations.retain(|operation| !(operation.kind() == ::graphql_orm::graphql::orm::GraphqlOperationKind::Query
                && [#(#disabled_query_fields),*].contains(&operation.field_name())));
        }
    };
    let mut disabled_mutation_fields = entity_meta
        .mutation_shapes
        .as_ref()
        .map(|selected| {
            [
                ("create", create_mutation_name),
                ("upsert", upsert_mutation_name),
                ("update", update_mutation_name),
                ("update_many", update_many_mutation_name),
                ("delete", delete_mutation_name),
                ("delete_many", delete_many_mutation_name),
            ]
            .into_iter()
            .filter(|(shape, _)| !selected.iter().any(|name| name == shape))
            .map(|(_, name)| name)
            .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if entity_meta.dependent_deletes {
        disabled_mutation_fields.push(delete_many_mutation_name);
    }
    let mutation_shape_metadata_filter = if disabled_mutation_fields.is_empty() {
        quote! {}
    } else {
        quote! {
            operations.retain(|operation| !(operation.kind() == ::graphql_orm::graphql::orm::GraphqlOperationKind::Mutation
                && [#(#disabled_mutation_fields),*].contains(&operation.field_name())));
        }
    };
    // The root fields each generated root object exposes: the descriptors
    // above, less the shapes the entity does not select.
    let exposed_root_fields = |kind: RootKind, disabled: &[&str]| {
        generated_root_fields
            .borrow()
            .iter()
            .filter(|(field_kind, name)| *field_kind == kind && !disabled.contains(&name.as_str()))
            .map(|(_, name)| name.clone())
            .collect::<Vec<_>>()
    };
    let query_root_fields = exposed_root_fields(RootKind::Query, &disabled_query_fields);
    let mutation_root_fields = exposed_root_fields(RootKind::Mutation, &disabled_mutation_fields);
    let subscription_root_fields = exposed_root_fields(RootKind::Subscription, &[]);
    let queries_opted_out = queries_disabled;
    let mutations_opted_out = mutations_disabled;
    let subscriptions_opted_out = subscriptions_disabled;
    // Resolver catalogue facts (#544). A root is named only where the
    // resolver enforces exactly that exposed root's static requirement, so the
    // catalogue never has to spell a requirement out.
    //
    // A traversal into this entity enforces its auth mode and the mapped
    // category's fixed scopes (`relation_traversal_authorization_tokens`).
    // That differs from the root when the category binds scope templates,
    // which refuse a traversal, or is undeclared while another read category
    // is declared, which the traversal then also requires.
    let traversal_matches_root = |category: &str| match operation_authorizations.get(category) {
        Some(authorization) => authorization.template_alternatives().is_none(),
        None => !TRAVERSAL_READ_CATEGORIES
            .iter()
            .any(|declared| operation_authorizations.contains_key(*declared)),
    };
    let optional_root = |named: bool, name: &str| {
        if named {
            quote! { ::std::option::Option::Some(#name) }
        } else {
            quote! { ::std::option::Option::None }
        }
    };
    let resolver_to_many_root = optional_root(
        !queries_disabled && query_shape_enabled("list") && traversal_matches_root("list"),
        list_query_name,
    );
    let single_read_root_exposed = !queries_disabled && query_shape_enabled("single");
    let resolver_to_one_root = optional_root(
        single_read_root_exposed && traversal_matches_root("single_read"),
        single_query_name,
    );
    // Entity resolvers enforce the auth mode and the `single_read` scopes. A
    // template is bound from key fields there, not from root arguments.
    let resolver_entity_root = optional_root(
        single_read_root_exposed
            && operation_authorizations
                .get("single_read")
                .is_none_or(|authorization| authorization.template_alternatives().is_none()),
        single_query_name,
    );
    let mut resolver_federation_keys = federation_keys
        .iter()
        .map(|key| {
            let fields = key.arguments.iter().map(|argument| &argument.graphql_name);
            quote! { &[#(#fields),*] }
        })
        .collect::<Vec<_>>();
    if entity_meta.node_id.is_some() {
        resolver_federation_keys
            .push(quote! { &[::graphql_orm::graphql::federation::NODE_ID_FIELD] });
    }
    let backend_marker = crate::backend::backend_marker_tokens(backend);
    let trusted_changed_source = if entity_meta.changed_source_companion.is_some() {
        quote! {
            <Self as ::graphql_orm::graphql::subscriptions::__ChangedCompanionTarget<#backend_marker>>::TRUSTED_CHANGED_SOURCE
        }
    } else {
        quote! { false }
    };
    let operation_metadata_impl = quote! {
        #[doc(hidden)]
        impl #struct_name {
            pub const __GOM_RESOLVER_FACTS: ::graphql_orm::graphql::orm::GeneratedResolverFacts =
                ::graphql_orm::graphql::orm::GeneratedResolverFacts {
                    federation_keys: &[#(#resolver_federation_keys),*],
                    to_many_root: #resolver_to_many_root,
                    to_one_root: #resolver_to_one_root,
                    entity_root: #resolver_entity_root,
                };
            pub const __GOM_QUERY_ROOT_FIELDS: &'static [&'static str] =
                &[#(#query_root_fields),*];
            pub const __GOM_MUTATION_ROOT_FIELDS: &'static [&'static str] =
                &[#(#mutation_root_fields),*];
            pub const __GOM_SUBSCRIPTION_ROOT_FIELDS: &'static [&'static str] =
                &[#(#subscription_root_fields),*];
            pub const __GOM_QUERIES_OPTED_OUT: bool = #queries_opted_out;
            pub const __GOM_MUTATIONS_OPTED_OUT: bool = #mutations_opted_out;
            pub const __GOM_SUBSCRIPTIONS_OPTED_OUT: bool = #subscriptions_opted_out;
            pub const __GOM_TRUSTED_CHANGED_SOURCE: bool = #trusted_changed_source;
        }

        #generated_write_config
        #upsert_lookup_impl

        impl ::graphql_orm::graphql::orm::GraphqlOperationMetadata for #struct_name {
            fn generated_graphql_operations(
            ) -> &'static [::graphql_orm::graphql::orm::GeneratedGraphqlOperationDescriptor] {
                static OPERATIONS: ::std::sync::OnceLock<
                    ::std::boxed::Box<[::graphql_orm::graphql::orm::GeneratedGraphqlOperationDescriptor]>
                > = ::std::sync::OnceLock::new();
                OPERATIONS.get_or_init(|| {
                    let mut operations = ::std::vec::Vec::from([
                        #(#operation_descriptors),*
                    ]);
                    #query_shape_metadata_filter
                    #mutation_shape_metadata_filter
                    operations.sort_by(|left, right| {
                        (
                            left.kind(),
                            left.field_name(),
                            left.category(),
                        ).cmp(&(
                            right.kind(),
                            right.field_name(),
                            right.category(),
                        ))
                    });
                    operations.into_boxed_slice()
                })
            }
        }
    };
    Ok(MetadataAndFederationEmission {
        federation_entity_resolvers,
        node_id_entity_resolver,
        disabled_mutation_fields: disabled_mutation_fields
            .into_iter()
            .map(str::to_owned)
            .collect(),
        operation_metadata_impl,
    })
}
