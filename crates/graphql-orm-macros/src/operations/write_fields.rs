use super::nested_create;
use super::sql_binds::{
    capture_client_supplied, contains_question_mark, ensure_pure_update_assignments,
    first_identifier_in, graphql_input_checks, integer_bind_tokens, is_unsigned_integer_type,
    push_field_sql_value_tokens, scalar_null_bind_tokens,
};
use super::subscriptions::changed_where_field;
use super::upsert::{ResolvedUpsertBoundKey, ResolvedUpsertConfig};
use crate::backend::{
    BackendKind, backend_delimit_identifier, backend_placeholder, backend_render_identifier_path,
};
use crate::entity::{
    decimal_definition_tokens, is_bool_type, is_byte_vec_type, is_option_type,
    is_serde_json_value_or_option, is_uuid_type, is_vec_type, option_inner_type,
    parse_field_metadata, scalar_text_bind_tokens, spatial_geometry_type_tokens,
    type_path_last_ident,
};
use crate::naming::graphql_field_name;
use quote::quote;
use syn::spanned::Spanned;
use syn::{DeriveInput, Field};

/// Single write-path helper for fields declaring `sort_normalizer = Path`.
///
/// Every generated INSERT, UPSERT (insert and update branches), and UPDATE
/// assignment emits the shadow column immediately after the source column from
/// the same post-`WriteInputTransform` input value.
struct SortKeyWriteSpec<'a> {
    shadow_col: String,
    shadow_col_sql: String,
    normalizer: &'a syn::Path,
    is_option: bool,
}

impl<'a> SortKeyWriteSpec<'a> {
    fn from_field(
        backend: BackendKind,
        db_col: &str,
        field_type: &syn::Type,
        meta: &'a crate::entity::FieldMetadata,
    ) -> Option<Self> {
        let normalizer = meta.sort_normalizer.as_ref()?;
        let shadow_col = meta.resolved_sort_column(db_col)?;
        let shadow_col_sql = backend_render_identifier_path(backend, &shadow_col);
        Some(Self {
            shadow_col,
            shadow_col_sql,
            normalizer,
            is_option: is_option_type(field_type),
        })
    }

    fn push_insert_bind(&self, field_name: &syn::Ident) -> proc_macro2::TokenStream {
        let normalizer = self.normalizer;
        if self.is_option {
            quote! {
                bind_values.push(::graphql_orm::graphql::orm::__sort_key_sql_value::<#normalizer>(
                    input.#field_name.as_deref(),
                ));
            }
        } else {
            quote! {
                bind_values.push(
                    ::graphql_orm::graphql::orm::__sort_key_sql_value_non_null::<#normalizer>(
                        input.#field_name.as_str(),
                    ),
                );
            }
        }
    }

    fn push_update_assignment(&self) -> proc_macro2::TokenStream {
        let shadow_col = &self.shadow_col;
        let shadow_set_clause_lit = format!("{} = ?", self.shadow_col_sql);
        let normalizer = self.normalizer;
        let bind_expr = if self.is_option {
            quote! {
                ::graphql_orm::graphql::orm::__sort_key_sql_value::<#normalizer>(val.as_deref())
            }
        } else {
            quote! {
                ::graphql_orm::graphql::orm::__sort_key_sql_value_non_null::<#normalizer>(
                    val.as_str(),
                )
            }
        };
        quote! {
            changed_fields.push(#shadow_col);
            set_clauses.push(::std::string::String::from(#shadow_set_clause_lit));
            values.push(#bind_expr);
        }
    }
}

pub(super) struct WriteFieldsInput<'a> {
    pub(super) input: &'a DeriveInput,
    pub(super) fields: &'a syn::punctuated::Punctuated<Field, syn::token::Comma>,
    pub(super) backend: BackendKind,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) update_input: &'a syn::Ident,
    pub(super) sql_table_name: &'a str,
    pub(super) graphql_rename_fields: Option<&'a str>,
    pub(super) serde_rename_all: Option<&'a str>,
    pub(super) auto_generated_pk: bool,
    pub(super) mssql_identity_pk: bool,
    pub(super) external_create_receipt: bool,
    pub(super) pk_field: &'a syn::Ident,
    pub(super) pk_type_ty: &'a syn::Type,
    pub(super) pk_column: &'a str,
    pub(super) pk_is_uuid: bool,
    pub(super) created_pk_value: &'a proc_macro2::TokenStream,
    pub(super) upsert_config: Option<&'a ResolvedUpsertConfig>,
    pub(super) upsert_bound_keys: &'a [ResolvedUpsertBoundKey],
    pub(super) supports_nested_create: bool,
    pub(super) nested_create: &'a nested_create::Declaration,
}

pub(super) struct WriteFieldsPlan {
    pub(super) create_input_fields: Vec<proc_macro2::TokenStream>,
    pub(super) graphql_create_input_fields: Vec<proc_macro2::TokenStream>,
    pub(super) create_input_from_graphql_fields: Vec<proc_macro2::TokenStream>,
    pub(super) update_input_fields: Vec<proc_macro2::TokenStream>,
    pub(super) graphql_update_input_fields: Vec<proc_macro2::TokenStream>,
    pub(super) update_input_from_graphql_fields: Vec<proc_macro2::TokenStream>,
    pub(super) insert_binds_graphql: Vec<proc_macro2::TokenStream>,
    pub(super) insert_binds_repo: Vec<proc_macro2::TokenStream>,
    pub(super) shared_create_fields: Vec<proc_macro2::TokenStream>,
    pub(super) update_input_checks: Vec<proc_macro2::TokenStream>,
    pub(super) upsert_unsigned_checks: Vec<proc_macro2::TokenStream>,
    pub(super) create_input_checks: Vec<proc_macro2::TokenStream>,
    pub(super) upsert_temporal_checks: Vec<proc_macro2::TokenStream>,
    pub(super) repository_create_temporal_checks: Vec<proc_macro2::TokenStream>,
    pub(super) create_client_supplied: proc_macro2::TokenStream,
    pub(super) update_client_supplied: proc_macro2::TokenStream,
    pub(super) repository_entity_hook_asks: bool,
    pub(super) upsert_change_binds_repo: Vec<proc_macro2::TokenStream>,
    pub(super) changed_where_fields: Vec<(String, String, proc_macro2::TokenStream)>,
    pub(super) nested_input_fields: Vec<proc_macro2::TokenStream>,
    pub(super) nested_input_conversion: Vec<proc_macro2::TokenStream>,
    pub(super) nested_context_bindings: Vec<proc_macro2::TokenStream>,
    pub(super) update_assignment_helpers: proc_macro2::TokenStream,
    pub(super) update_assignments_shared_with_graphql: bool,
    pub(super) update_assignments_repo_call: proc_macro2::TokenStream,
    pub(super) update_assignments_graphql_call: proc_macro2::TokenStream,
    pub(super) has_updated_at_column: bool,
    pub(super) upsert_clock_expr: Option<&'static str>,
    pub(super) upsert_clock: proc_macro2::TokenStream,
    pub(super) repository_updated_at: proc_macro2::TokenStream,
    pub(super) graphql_updated_at: proc_macro2::TokenStream,
    pub(super) insert_sql: String,
    pub(super) upsert_insert_columns: Vec<String>,
    pub(super) upsert_insert_values_numbered: Vec<String>,
    pub(super) upsert_update_columns: Vec<String>,
    pub(super) create_mutation_field_literals: Vec<syn::LitStr>,
    pub(super) created_pk_init: proc_macro2::TokenStream,
    pub(super) prepend_pk_bind: proc_macro2::TokenStream,
    pub(super) upsert_change_field_literals: Vec<syn::LitStr>,
    pub(super) upsert_update_column_literals: Vec<syn::LitStr>,
    pub(super) upsert_insert_column_literals: Vec<syn::LitStr>,
    pub(super) upsert_insert_value_literals: Vec<syn::LitStr>,
    pub(super) upsert_conflict_column_literals: Vec<syn::LitStr>,
    pub(super) searchable_field_match: proc_macro2::TokenStream,
}

pub(super) fn build_write_fields_plan(args: WriteFieldsInput<'_>) -> syn::Result<WriteFieldsPlan> {
    let WriteFieldsInput {
        input,
        fields,
        backend,
        struct_name,
        update_input,
        sql_table_name,
        graphql_rename_fields,
        serde_rename_all,
        auto_generated_pk,
        mssql_identity_pk,
        external_create_receipt,
        pk_field,
        pk_type_ty,
        pk_column,
        pk_is_uuid,
        created_pk_value,
        upsert_config,
        upsert_bound_keys,
        supports_nested_create,
        nested_create,
    } = args;
    let mut nested_graphql_input_names = std::collections::HashSet::new();
    let mut nested_input_fields = Vec::new();
    let mut nested_input_conversion = Vec::new();
    let mut nested_context_bindings = Vec::new();
    // Generate input fields (excluding primary key for create, all optional for update)
    let mut create_input_fields: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut graphql_create_input_fields: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut create_input_from_graphql_fields: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut update_input_fields: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut graphql_update_input_fields: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut update_input_from_graphql_fields: Vec<proc_macro2::TokenStream> = Vec::new();

    // For SQL generation
    let mut insert_columns: Vec<String> = Vec::new();
    let mut insert_value_exprs: Vec<String> = Vec::new();
    let mut insert_default_columns: Vec<String> = Vec::new();
    let mut insert_default_exprs: Vec<String> = Vec::new();
    let mut insert_binds_graphql: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut insert_binds_repo: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut update_field_checks_graphql: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut update_field_checks_repo: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut shared_create_fields = Vec::new();
    let mut shared_update_fields = Vec::new();
    // Unsigned range and SQL Server temporal checks on supplied input values.
    let mut update_input_checks = Vec::new();
    let mut upsert_unsigned_checks = Vec::new();
    let mut create_input_checks = Vec::new();
    let mut upsert_temporal_checks = Vec::new();
    let mut repository_create_temporal_checks = Vec::new();
    // Which key-less optional fields the GraphQL client supplied, recorded
    // before an input transform or hook can change the input. A GraphQL write
    // asks about a key-less field only when the client could and did send it.
    let mut create_client_supplied: Vec<proc_macro2::TokenStream> = Vec::new();
    let mut update_client_supplied: Vec<proc_macro2::TokenStream> = Vec::new();
    let repository_entity_hook_asks = crate::entity::has_repository_entity_attribute(&input.attrs);
    let mut upsert_update_columns: Vec<String> = Vec::new();
    let mut upsert_change_fields: Vec<String> = Vec::new();
    let mut upsert_change_binds_repo: Vec<proc_macro2::TokenStream> = Vec::new();
    let upsert_target_db_columns = upsert_config
        .as_ref()
        .map(|config| {
            config
                .fields
                .iter()
                .map(|field| field.db_column.clone())
                .collect::<std::collections::HashSet<_>>()
        })
        .unwrap_or_default();

    // Track string-filterable fields for search_similar
    let mut string_filterable_fields: Vec<(syn::Ident, bool)> = Vec::new(); // (field_name, is_option)

    let mut changed_where_fields = Vec::new();
    for field in fields {
        let field_name = field.ident.as_ref().ok_or_else(|| {
            syn::Error::new_spanned(field, "GraphQLOperations requires named fields")
        })?;
        let field_type = &field.ty;
        let meta = parse_field_metadata(field)?;
        let rust_name = field_name.to_string();
        let graphql_name =
            graphql_field_name(&meta, &rust_name, graphql_rename_fields, serde_rename_all);

        if meta.subscription_filterable {
            changed_where_fields.push(changed_where_field(field, &meta, &graphql_name)?);
        }

        // Skip relations and computed fields
        if meta.is_relation || meta.skip_db {
            continue;
        }

        if meta.spatial.is_some() {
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
        }

        let db_col = meta.db_column.clone().unwrap_or_else(|| rust_name.clone());
        let db_col_sql = backend_render_identifier_path(backend, &db_col);
        let sort_key_spec = SortKeyWriteSpec::from_field(backend, &db_col, field_type, &meta);
        let is_json_like_field = meta.is_json_field || meta.spatial.is_some();
        // One rule on every generated write path: the field write decision is
        // asked for each field written, with its declared key or `None`.
        let write_policy_key = match &meta.write_policy {
            Some(policy_key) => quote! { ::std::option::Option::Some(#policy_key) },
            None => quote! { ::std::option::Option::None },
        };

        // Track string-filterable fields for fuzzy search
        if meta.filter_exposure().is_enabled() && meta.filterable.as_deref() == Some("string") {
            string_filterable_fields.push((field_name.clone(), is_option_type(field_type)));
        }

        // Skip auto-generated primary key, timestamps, and skip_input fields (e.g. password_hash)
        // But #[input_only] overrides skip_input (allows write-only fields like encrypted credentials)
        let is_timestamp = meta.timestamp_behavior(&rust_name).exclude_input;
        let include_in_create =
            (!meta.is_primary_key || !auto_generated_pk) && !is_timestamp && meta.write;
        let include_generated_default_in_create = (!meta.is_primary_key || !auto_generated_pk)
            && !is_timestamp
            && !meta.write
            && meta.default.is_some();
        let validate_unsigned = (backend == BackendKind::Mssql
            && !is_json_like_field
            && meta.decimal.is_none()
            && is_unsigned_integer_type(field_type))
        .then(|| {
            let sql_type = meta.mssql_type.as_deref().unwrap_or("");
            quote! { ::graphql_orm::graphql::orm::SqlValue::validate_mssql_unsigned(value as u64, #sql_type)?; }
        });
        let validate_temporal = meta
            .mssql_type
            .as_deref()
            .filter(|sql_type| crate::entity::is_mssql_temporal_type(sql_type))
            .map(|sql_type| quote! {
                ::graphql_orm::graphql::orm::SqlValue::validate_mssql_temporal(value, #sql_type, #graphql_name)?;
            });
        let input_field_start = graphql_create_input_fields.len();
        let conversion_start = create_input_from_graphql_fields.len();
        if include_in_create {
            let graphql_include_in_create = !meta.skip_input || meta.input_only;
            if let Some(validate) = &validate_unsigned {
                let check = if is_option_type(field_type) {
                    quote! {
                        if let ::std::option::Option::Some(value) = input.#field_name {
                            #validate
                        }
                    }
                } else {
                    quote! {
                        let value = input.#field_name;
                        #validate
                    }
                };
                // Reject out-of-range original inputs before the journal can claim them.
                if external_create_receipt && graphql_include_in_create {
                    create_input_checks.push(check.clone());
                }
                upsert_unsigned_checks.push(check);
            }
            if let Some(validate) = &validate_temporal {
                let check = if is_option_type(field_type) {
                    quote! {
                        if let ::std::option::Option::Some(value) = &input.#field_name {
                            #validate
                        }
                    }
                } else {
                    quote! {{
                        let value = &input.#field_name;
                        #validate
                    }}
                };
                if graphql_include_in_create {
                    create_input_checks.push(check.clone());
                    upsert_temporal_checks.push(check.clone());
                } else if upsert_bound_keys
                    .iter()
                    .any(|key| key.field_name == *field_name)
                {
                    // A principal binding is server-only. Its refusal does
                    // not disclose the bound column or the supplied value.
                    upsert_temporal_checks.push(quote! {
                        (|| -> ::graphql_orm::Result<()> {
                            #check
                            ::std::result::Result::Ok(())
                        })().map_err(|_| ::graphql_orm::graphql::errors::sqlx_error_from_public(
                            ::graphql_orm::graphql::errors::OrmPublicError::forbidden(),
                        ))?;
                    });
                }
                repository_create_temporal_checks.push(check);
            }
            if supports_nested_create
                && graphql_include_in_create
                && !nested_graphql_input_names.insert(graphql_name.clone())
            {
                return Err(syn::Error::new_spanned(
                    field_name,
                    format!("duplicate nested_create input field `{graphql_name}`"),
                ));
            }
            let graphql_create_field_type =
                crate::entity::graphql_write_input_type(field_type, &meta);
            // A field with a declared key is asked as before, also when the
            // optional input is absent. A key-less field is asked only when it
            // is part of the GraphQL input type and the client supplied it; a
            // required input is always supplied.
            let keyless = meta.write_policy.is_none();
            let graphql_create_asks = !keyless || graphql_include_in_create;
            let graphql_create_condition = if keyless && is_option_type(field_type) {
                create_client_supplied.push(quote! {
                    input.#field_name.is_some().then_some(#graphql_name)
                });
                quote! { __gom_client_supplied.contains(#graphql_name) }
            } else {
                quote! { true }
            };
            let _ = &graphql_create_condition;
            {
                let conflict_key = upsert_target_db_columns.contains(&db_col);
                let update_candidate = !meta.is_primary_key && !conflict_key;
                let field_check = quote! { ::graphql_orm::graphql::orm::GeneratedCreateFieldCheck };
                let create_check = if !graphql_create_asks {
                    quote! { #field_check::Never }
                } else if keyless && is_option_type(field_type) {
                    quote! { #field_check::WhenSupplied }
                } else {
                    quote! { #field_check::Always }
                };
                // A hit assigns even omitted fields, except for columns the
                // upsert does not update. A managed version does not add an
                // update check of its own.
                let update_check = if !update_candidate {
                    quote! { #field_check::Never }
                } else if meta.managed_version {
                    create_check.clone()
                } else {
                    quote! { #field_check::Always }
                };
                // Repository code writes every create field; ORM-managed columns
                // are not the caller's to write and are not asked about.
                let repo_create = !repository_entity_hook_asks && !meta.managed_version;
                let repo_upsert_create = upsert_config.is_some() && !meta.managed_version;
                let repo_upsert_update =
                    upsert_config.is_some() && !meta.managed_version && update_candidate;
                if graphql_create_asks
                    || (update_candidate && !meta.managed_version)
                    || repo_create
                    || repo_upsert_create
                {
                    let clear = if is_option_type(field_type) {
                        quote! { ::std::option::Option::Some(|input| input.#field_name = ::std::option::Option::None) }
                    } else {
                        quote! { ::std::option::Option::None }
                    };
                    shared_create_fields.push(quote! {
                        ::graphql_orm::graphql::orm::GeneratedCreateField {
                            name: #graphql_name,
                            policy: #write_policy_key,
                            column: #db_col,
                            conflict_key: #conflict_key,
                            create_check: #create_check,
                            update_check: #update_check,
                            repo_create: #repo_create,
                            repo_upsert_create: #repo_upsert_create,
                            repo_upsert_update: #repo_upsert_update,
                            value: |input| &input.#field_name,
                            clear: #clear,
                        }
                    });
                }
            }
            // For create: use the field type directly (required fields stay required)
            create_input_fields.push(quote! {
                pub #field_name: #field_type,
            });
            if graphql_include_in_create {
                graphql_create_input_fields.push(quote! {
                    #[graphql(name = #graphql_name)]
                    pub #field_name: #graphql_create_field_type,
                });
                if is_json_like_field {
                    if option_inner_type(field_type).is_some() {
                        create_input_from_graphql_fields.push(quote! {
                            #field_name: input.#field_name.map(|value| value.0),
                        });
                    } else {
                        create_input_from_graphql_fields.push(quote! {
                            #field_name: input.#field_name.0,
                        });
                    }
                } else {
                    create_input_from_graphql_fields.push(quote! {
                        #field_name: input.#field_name,
                    });
                }
            } else {
                create_input_from_graphql_fields.push(quote! {
                    #field_name: ::std::default::Default::default(),
                });
            }

            if !nested_create.keys.is_empty() {
                if let Some(index) = nested_create
                    .keys
                    .iter()
                    .position(|key| &key.name == field_name)
                {
                    let index = syn::Index::from(index);
                    nested_input_conversion.push(quote! { #field_name: binding.#index.clone(), });
                    nested_context_bindings.push(quote! {
                        values.insert(
                            ::graphql_orm::async_graphql::Name::new(#graphql_name),
                            ::graphql_orm::async_graphql::InputType::to_value(&binding.#index),
                        );
                    });
                } else {
                    nested_input_fields
                        .extend_from_slice(&graphql_create_input_fields[input_field_start..]);
                    nested_input_conversion
                        .extend_from_slice(&create_input_from_graphql_fields[conversion_start..]);
                }
            }

            if upsert_config.is_some() {
                let upsert_conflict_column = upsert_target_db_columns.contains(&db_col);
                let upsert_update_candidate = !meta.is_primary_key && !upsert_conflict_column;

                if upsert_update_candidate {
                    upsert_update_columns.push(db_col.clone());
                    upsert_change_fields.push(db_col.clone());
                    upsert_change_binds_repo.push(push_field_sql_value_tokens(
                        backend,
                        struct_name,
                        quote! { input.#field_name.clone() },
                        field_type,
                        &meta,
                        quote! { ::graphql_orm::sqlx::Error },
                    ));
                    if let Some(ref sort_key) = sort_key_spec {
                        upsert_update_columns.push(sort_key.shadow_col.clone());
                        upsert_change_fields.push(sort_key.shadow_col.clone());
                        upsert_change_binds_repo.push(sort_key.push_insert_bind(field_name));
                    }
                }
            }

            // Track columns for INSERT
            insert_columns.push(db_col.clone());
            insert_value_exprs.push(
                meta.spatial
                    .as_ref()
                    .map(|spatial| {
                        if backend == BackendKind::Postgres {
                            format!("ST_SetSRID(ST_GeomFromGeoJSON(?::jsonb), {})", spatial.srid)
                        } else {
                            "?".to_string()
                        }
                    })
                    .unwrap_or_else(|| "?".to_string()),
            );

            // Generate bind value push based on field type
            // We push to bind_values vector to avoid lifetime issues with ::graphql_orm::sqlx::query
            if meta.decimal.is_some() || meta.mssql_type.is_some() || meta.spatial.is_some() {
                insert_binds_graphql.push(push_field_sql_value_tokens(
                    backend,
                    struct_name,
                    quote! { input.#field_name.clone() },
                    field_type,
                    &meta,
                    quote! { ::graphql_orm::async_graphql::Error },
                ));
                insert_binds_repo.push(push_field_sql_value_tokens(
                    backend,
                    struct_name,
                    quote! { input.#field_name.clone() },
                    field_type,
                    &meta,
                    quote! { ::graphql_orm::sqlx::Error },
                ));
            } else if meta.is_boolean_field || is_bool_type(field_type) {
                if is_option_type(field_type) {
                    let bind_tokens = quote! {
                        match input.#field_name {
                            ::std::option::Option::Some(b) => bind_values.push(#struct_name::__gom_bool_sql_value(b)),
                            ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::BoolNull),
                        }
                    };
                    insert_binds_graphql.push(bind_tokens.clone());
                    insert_binds_repo.push(bind_tokens);
                } else {
                    let bind_tokens = quote! {
                        bind_values.push(#struct_name::__gom_bool_sql_value(input.#field_name));
                    };
                    insert_binds_graphql.push(bind_tokens.clone());
                    insert_binds_repo.push(bind_tokens);
                }
            } else if meta.is_json_field
                || (is_vec_type(field_type) && !is_byte_vec_type(field_type))
            {
                if is_option_type(field_type) {
                    insert_binds_graphql.push(quote! {
                        match &input.#field_name {
                            ::std::option::Option::Some(value) => bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::async_graphql::Error>(value)?),
                            ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                        }
                    });
                    insert_binds_repo.push(quote! {
                        match &input.#field_name {
                            ::std::option::Option::Some(value) => bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::sqlx::Error>(value)?),
                            ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                        }
                    });
                } else {
                    insert_binds_graphql.push(quote! {
                        bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::async_graphql::Error>(&input.#field_name)?);
                    });
                    insert_binds_repo.push(quote! {
                        bind_values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::sqlx::Error>(&input.#field_name)?);
                    });
                }
            } else if is_uuid_type(field_type) {
                if is_option_type(field_type) {
                    let bind_tokens = quote! {
                        match input.#field_name {
                            ::std::option::Option::Some(v) => bind_values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(v)),
                            ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::UuidNull),
                        }
                    };
                    insert_binds_graphql.push(bind_tokens.clone());
                    insert_binds_repo.push(bind_tokens);
                } else {
                    let bind_tokens = quote! {
                        bind_values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(input.#field_name));
                    };
                    insert_binds_graphql.push(bind_tokens.clone());
                    insert_binds_repo.push(bind_tokens);
                }
            } else if option_inner_type(field_type)
                .and_then(type_path_last_ident)
                .is_some_and(|ident| {
                    matches!(
                        ident.to_string().as_str(),
                        "i8" | "i16"
                            | "i32"
                            | "i64"
                            | "isize"
                            | "u8"
                            | "u16"
                            | "u32"
                            | "u64"
                            | "usize"
                    )
                })
            {
                let integer_bind = integer_bind_tokens(backend, field_type, &meta, quote! { v });
                let bind_tokens = quote! {
                    match input.#field_name {
                        ::std::option::Option::Some(v) => bind_values.push(#integer_bind),
                        ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::IntNull),
                    }
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            } else if option_inner_type(field_type)
                .and_then(type_path_last_ident)
                .is_some_and(|ident| matches!(ident.to_string().as_str(), "f32" | "f64"))
            {
                let bind_tokens = quote! {
                    match input.#field_name {
                        ::std::option::Option::Some(v) => bind_values.push(::graphql_orm::graphql::orm::SqlValue::Float(v.into())),
                        ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::FloatNull),
                    }
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            } else if type_path_last_ident(field_type).is_some_and(|ident| {
                matches!(
                    ident.to_string().as_str(),
                    "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
                )
            }) {
                let integer_bind =
                    integer_bind_tokens(backend, field_type, &meta, quote! { input.#field_name });
                let bind_tokens = quote! {
                    bind_values.push(#integer_bind);
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            } else if type_path_last_ident(field_type)
                .is_some_and(|ident| matches!(ident.to_string().as_str(), "f32" | "f64"))
            {
                let bind_tokens = quote! {
                    bind_values.push(::graphql_orm::graphql::orm::SqlValue::Float(input.#field_name.into()));
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            } else if is_byte_vec_type(field_type) {
                let bind_tokens = quote! {
                    bind_values.push(::graphql_orm::graphql::orm::SqlValue::Bytes(input.#field_name.clone()));
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            } else if is_option_type(field_type)
                && option_inner_type(field_type).is_some_and(is_byte_vec_type)
            {
                let bind_tokens = quote! {
                    match &input.#field_name {
                        ::std::option::Option::Some(v) => bind_values.push(::graphql_orm::graphql::orm::SqlValue::Bytes(v.clone())),
                        ::std::option::Option::None => bind_values.push(::graphql_orm::graphql::orm::SqlValue::BytesNull),
                    }
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            } else if is_option_type(field_type) {
                let value_expr = scalar_text_bind_tokens(field_type, &meta, quote! { v });
                let null_expr = scalar_null_bind_tokens(&meta);

                let bind_tokens = quote! {
                    match &input.#field_name {
                        ::std::option::Option::Some(v) => bind_values.push(#value_expr),
                        ::std::option::Option::None => bind_values.push(#null_expr),
                    }
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            } else {
                let value_expr =
                    scalar_text_bind_tokens(field_type, &meta, quote! { &input.#field_name });

                let bind_tokens = quote! {
                    bind_values.push(#value_expr);
                };
                insert_binds_graphql.push(bind_tokens.clone());
                insert_binds_repo.push(bind_tokens);
            }
            if let Some(ref sort_key) = sort_key_spec {
                insert_columns.push(sort_key.shadow_col.clone());
                insert_value_exprs.push("?".to_string());
                let key_bind = sort_key.push_insert_bind(field_name);
                insert_binds_graphql.push(key_bind.clone());
                insert_binds_repo.push(key_bind);
            }
        } else if include_generated_default_in_create {
            insert_default_columns.push(db_col.clone());
            insert_default_exprs.push(
                meta.default
                    .clone()
                    // include_generated_default_in_create requires an explicit default.
                    .expect("generated create default must exist"),
            );
        }

        // For update: wrap in Option to make all fields optional (skip PK, timestamps, skip_input)
        // But #[input_only] overrides skip_input (allows write-only fields like encrypted credentials)
        let is_timestamp = meta.timestamp_behavior(&rust_name).exclude_input;
        if !meta.is_primary_key && !is_timestamp && meta.write {
            // All update fields are wrapped in Option (even if already optional)
            // This allows distinguishing between "not provided" and "set to null"
            let graphql_check_index = update_field_checks_graphql.len();
            let repo_check_index = update_field_checks_repo.len();
            let is_already_optional = is_option_type(field_type);
            if let Some(validate) = &validate_unsigned {
                let supplied = if is_already_optional {
                    quote! { ::std::option::Option::Some(::std::option::Option::Some(value)) }
                } else {
                    quote! { ::std::option::Option::Some(value) }
                };
                update_input_checks.push(quote! {
                    if let #supplied = input.#field_name {
                        #validate
                    }
                });
            }
            let check_update_temporal = validate_temporal.as_ref().map(|validate| {
                let supplied = if is_already_optional {
                    quote! { ::std::option::Option::Some(::std::option::Option::Some(value)) }
                } else {
                    quote! { ::std::option::Option::Some(value) }
                };
                quote! {
                    if let #supplied = &input.#field_name {
                        #validate
                    }
                }
            });
            if let Some(check) = &check_update_temporal {
                update_input_checks.push(check.clone());
            }
            let update_type = quote! { ::std::option::Option<#field_type> };
            let graphql_update_type = if let Some(inner_type) = option_inner_type(field_type) {
                if is_json_like_field {
                    quote! { ::graphql_orm::async_graphql::MaybeUndefined<::graphql_orm::async_graphql::Json<#inner_type>> }
                } else {
                    quote! { ::graphql_orm::async_graphql::MaybeUndefined<#inner_type> }
                }
            } else if is_json_like_field {
                quote! { ::std::option::Option<::graphql_orm::async_graphql::Json<#field_type>> }
            } else {
                quote! { #update_type }
            };
            let graphql_include_in_update = !meta.skip_input || meta.input_only;
            update_input_fields.push(quote! {
                pub #field_name: #update_type,
            });
            if graphql_include_in_update {
                graphql_update_input_fields.push(quote! {
                    #[graphql(name = #graphql_name)]
                    pub #field_name: #graphql_update_type,
                });
                if is_json_like_field && is_already_optional {
                    update_input_from_graphql_fields.push(quote! {
                        #field_name: match input.#field_name {
                            ::graphql_orm::async_graphql::MaybeUndefined::Value(value) => ::std::option::Option::Some(::std::option::Option::Some(value.0)),
                            ::graphql_orm::async_graphql::MaybeUndefined::Null => ::std::option::Option::Some(::std::option::Option::None),
                            ::graphql_orm::async_graphql::MaybeUndefined::Undefined => ::std::option::Option::None,
                        },
                    });
                } else if is_json_like_field {
                    update_input_from_graphql_fields.push(quote! {
                        #field_name: input.#field_name.map(|value| value.0),
                    });
                } else if is_already_optional {
                    update_input_from_graphql_fields.push(quote! {
                        #field_name: input.#field_name.into(),
                    });
                } else {
                    update_input_from_graphql_fields.push(quote! {
                        #field_name: input.#field_name,
                    });
                }
            } else {
                update_input_from_graphql_fields.push(quote! {
                    #field_name: ::std::default::Default::default(),
                });
            }

            let keyless = meta.write_policy.is_none();
            let graphql_update_asks = !keyless || graphql_include_in_update;
            if keyless {
                update_client_supplied.push(quote! {
                    input.#field_name.is_some().then_some(#graphql_name)
                });
            }
            let repo_update_check = !repository_entity_hook_asks && !meta.managed_version;
            let field_check = quote! { ::graphql_orm::graphql::orm::GeneratedCreateFieldCheck };
            let graphql_update_check = if !graphql_update_asks {
                quote! { #field_check::Never }
            } else if keyless {
                quote! { #field_check::WhenSupplied }
            } else {
                quote! { #field_check::Always }
            };
            if graphql_update_asks || repo_update_check {
                shared_update_fields.push(quote! {
                    ::graphql_orm::graphql::orm::GeneratedUpdateField {
                        name: #graphql_name,
                        policy: #write_policy_key,
                        graphql_check: #graphql_update_check,
                        repo_check: #repo_update_check,
                        value: |input| input.#field_name.as_ref().map(|v| v as &(dyn ::std::any::Any + ::std::marker::Send + ::std::marker::Sync)),
                        clear: |input| input.#field_name = ::std::option::Option::None,
                    }
                });
            }

            let set_clause_lit = format!("{db_col_sql} = ?");
            if let Some(spatial) = &meta.spatial {
                let spatial_value_expr = if backend == BackendKind::Postgres {
                    format!("ST_SetSRID(ST_GeomFromGeoJSON(?::jsonb), {})", spatial.srid)
                } else {
                    "?".to_string()
                };
                let spatial_set_clause_lit = format!("{db_col_sql} = {spatial_value_expr}");
                let geometry_type = spatial_geometry_type_tokens(
                    &spatial.geometry_type,
                    proc_macro2::Span::call_site(),
                )?;
                let srid = spatial.srid;
                if is_already_optional {
                    update_field_checks_graphql.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#spatial_set_clause_lit));
                            match val {
                                ::std::option::Option::Some(value) => values.push(
                                    #struct_name::__gom_spatial_sql_value::<::graphql_orm::async_graphql::Error>(
                                        value,
                                        ::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid),
                                    )?
                                ),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                            }
                        }
                    });
                    update_field_checks_repo.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#spatial_set_clause_lit));
                            match val {
                                ::std::option::Option::Some(value) => values.push(
                                    #struct_name::__gom_spatial_sql_value::<::graphql_orm::sqlx::Error>(
                                        value,
                                        ::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid),
                                    )?
                                ),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                            }
                        }
                    });
                } else {
                    update_field_checks_graphql.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#spatial_set_clause_lit));
                            values.push(
                                #struct_name::__gom_spatial_sql_value::<::graphql_orm::async_graphql::Error>(
                                    val,
                                    ::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid),
                                )?
                            );
                        }
                    });
                    update_field_checks_repo.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#spatial_set_clause_lit));
                            values.push(
                                #struct_name::__gom_spatial_sql_value::<::graphql_orm::sqlx::Error>(
                                    val,
                                    ::graphql_orm::graphql::orm::SpatialColumnDef::geometry(#geometry_type, #srid),
                                )?
                            );
                        }
                    });
                }
            } else if meta.is_boolean_field || is_bool_type(field_type) {
                if is_already_optional {
                    // Option<Option<bool>> case
                    let update_tokens = quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            match val {
                                ::std::option::Option::Some(b) => values.push(#struct_name::__gom_bool_sql_value(*b)),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::BoolNull),
                            }
                        }
                    };
                    update_field_checks_graphql.push(update_tokens.clone());
                    update_field_checks_repo.push(update_tokens);
                } else {
                    // Option<bool> case
                    let update_tokens = quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            values.push(#struct_name::__gom_bool_sql_value(*val));
                        }
                    };
                    update_field_checks_graphql.push(update_tokens.clone());
                    update_field_checks_repo.push(update_tokens);
                }
            } else if meta.is_json_field
                || (is_vec_type(field_type) && !is_byte_vec_type(field_type))
            {
                if is_already_optional {
                    update_field_checks_graphql.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            match val {
                                ::std::option::Option::Some(value) => values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::async_graphql::Error>(value)?),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                            }
                        }
                    });
                    update_field_checks_repo.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            match val {
                                ::std::option::Option::Some(value) => values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::sqlx::Error>(value)?),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::JsonNull),
                            }
                        }
                    });
                } else {
                    update_field_checks_graphql.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::async_graphql::Error>(val)?);
                        }
                    });
                    update_field_checks_repo.push(quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            values.push(::graphql_orm::graphql::orm::json_sql_value::<_, ::graphql_orm::sqlx::Error>(val)?);
                        }
                    });
                }
            } else if is_uuid_type(field_type) {
                if is_already_optional {
                    let update_tokens = quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            match val {
                                ::std::option::Option::Some(v) => values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(*v)),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::UuidNull),
                            }
                        }
                    };
                    update_field_checks_graphql.push(update_tokens.clone());
                    update_field_checks_repo.push(update_tokens);
                } else {
                    let update_tokens = quote! {
                        if let ::std::option::Option::Some(ref val) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            values.push(::graphql_orm::graphql::orm::SqlValue::Uuid(*val));
                        }
                    };
                    update_field_checks_graphql.push(update_tokens.clone());
                    update_field_checks_repo.push(update_tokens);
                }
            } else if meta.decimal.is_some() {
                let definition = decimal_definition_tokens(&meta);
                let graphql_tokens = if is_already_optional {
                    quote! {
                        if let ::std::option::Option::Some(ref value) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            match value {
                                ::std::option::Option::Some(value) => values.push(
                                    ::graphql_orm::graphql::orm::decimal_sql_value::<::graphql_orm::async_graphql::Error>(*value, #definition)?
                                ),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::DecimalNull(#definition)),
                            }
                        }
                    }
                } else {
                    quote! {
                        if let ::std::option::Option::Some(value) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            values.push(
                                ::graphql_orm::graphql::orm::decimal_sql_value::<::graphql_orm::async_graphql::Error>(value, #definition)?
                            );
                        }
                    }
                };
                let repository_tokens = if is_already_optional {
                    quote! {
                        if let ::std::option::Option::Some(ref value) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            match value {
                                ::std::option::Option::Some(value) => values.push(
                                    ::graphql_orm::graphql::orm::decimal_sql_value::<::graphql_orm::sqlx::Error>(*value, #definition)?
                                ),
                                ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::DecimalNull(#definition)),
                            }
                        }
                    }
                } else {
                    quote! {
                        if let ::std::option::Option::Some(value) = input.#field_name {
                            changed_fields.push(#db_col);
                            set_clauses.push(::std::string::String::from(#set_clause_lit));
                            values.push(
                                ::graphql_orm::graphql::orm::decimal_sql_value::<::graphql_orm::sqlx::Error>(value, #definition)?
                            );
                        }
                    }
                };
                update_field_checks_graphql.push(graphql_tokens);
                update_field_checks_repo.push(repository_tokens);
            } else if is_already_optional
                && option_inner_type(field_type)
                    .and_then(type_path_last_ident)
                    .is_some_and(|ident| {
                        matches!(
                            ident.to_string().as_str(),
                            "i8" | "i16"
                                | "i32"
                                | "i64"
                                | "isize"
                                | "u8"
                                | "u16"
                                | "u32"
                                | "u64"
                                | "usize"
                        )
                    })
            {
                let integer_bind = integer_bind_tokens(backend, field_type, &meta, quote! { *v });
                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        match val {
                            ::std::option::Option::Some(v) => values.push(#integer_bind),
                            ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::IntNull),
                        }
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            } else if is_already_optional
                && option_inner_type(field_type)
                    .and_then(type_path_last_ident)
                    .is_some_and(|ident| matches!(ident.to_string().as_str(), "f32" | "f64"))
            {
                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        match val {
                            ::std::option::Option::Some(v) => values.push(::graphql_orm::graphql::orm::SqlValue::Float((*v).into())),
                            ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::FloatNull),
                        }
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            } else if is_already_optional
                && option_inner_type(field_type).is_some_and(is_byte_vec_type)
            {
                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        match val {
                            ::std::option::Option::Some(v) => values.push(::graphql_orm::graphql::orm::SqlValue::Bytes(v.clone())),
                            ::std::option::Option::None => values.push(::graphql_orm::graphql::orm::SqlValue::BytesNull),
                        }
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            } else if is_already_optional {
                // Field type is already Option<T>, update type is Option<Option<T>>
                let value_expr = scalar_text_bind_tokens(field_type, &meta, quote! { v });
                let null_expr = scalar_null_bind_tokens(&meta);
                let sort_key_update = sort_key_spec
                    .as_ref()
                    .map(SortKeyWriteSpec::push_update_assignment)
                    .unwrap_or_default();

                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        match val {
                            ::std::option::Option::Some(v) => values.push(#value_expr),
                            ::std::option::Option::None => values.push(#null_expr),
                        }
                        #sort_key_update
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            } else if type_path_last_ident(field_type).is_some_and(|ident| {
                matches!(
                    ident.to_string().as_str(),
                    "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
                )
            }) {
                let integer_bind = integer_bind_tokens(backend, field_type, &meta, quote! { *val });
                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        values.push(#integer_bind);
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            } else if type_path_last_ident(field_type)
                .is_some_and(|ident| matches!(ident.to_string().as_str(), "f32" | "f64"))
            {
                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Float((*val).into()));
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            } else if is_byte_vec_type(field_type) {
                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        values.push(::graphql_orm::graphql::orm::SqlValue::Bytes(val.clone()));
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            } else {
                // Field type is T, update type is Option<T>
                let value_expr = scalar_text_bind_tokens(field_type, &meta, quote! { val });
                let sort_key_update = sort_key_spec
                    .as_ref()
                    .map(SortKeyWriteSpec::push_update_assignment)
                    .unwrap_or_default();

                let update_tokens = quote! {
                    if let ::std::option::Option::Some(ref val) = input.#field_name {
                        changed_fields.push(#db_col);
                        set_clauses.push(::std::string::String::from(#set_clause_lit));
                        values.push(#value_expr);
                        #sort_key_update
                    }
                };
                update_field_checks_graphql.push(update_tokens.clone());
                update_field_checks_repo.push(update_tokens);
            }
            if let Some(sql_type) = &meta.mssql_type {
                let wrap = |check: &mut proc_macro2::TokenStream,
                            validate: Option<proc_macro2::TokenStream>| {
                    *check = quote! {{
                        #validate
                        let bind_start = values.len();
                        #check
                        for value in &mut values[bind_start..] {
                            *value = ::std::mem::replace(
                                value, ::graphql_orm::graphql::orm::SqlValue::Null
                            ).with_mssql_write_type(#sql_type);
                        }
                    }};
                };
                let graphql_validate = check_update_temporal
                    .as_ref()
                    .map(|check| graphql_input_checks(std::slice::from_ref(check)));
                for check in &mut update_field_checks_graphql[graphql_check_index..] {
                    wrap(check, graphql_validate.clone());
                }
                for check in &mut update_field_checks_repo[repo_check_index..] {
                    wrap(check, check_update_temporal.clone());
                }
            }
        }
    }

    nested_create.validate_input_names(&mut nested_graphql_input_names)?;

    // The per-field UPDATE assignments are pure and synchronous. Every generated
    // update path needs the same list, so it is emitted once per entity and
    // called, instead of being spliced into each async body (#677). Field write
    // policy checks are not part of it: they stay inline at each call site.
    ensure_pure_update_assignments(
        "update_field_checks_repo",
        &update_field_checks_repo,
        struct_name.span(),
    )?;
    ensure_pure_update_assignments(
        "update_field_checks_graphql",
        &update_field_checks_graphql,
        struct_name.span(),
    )?;
    // The GraphQL resolver shares the repository helper only when the two lists
    // are token-identical and cannot leave the helper early.
    // Capture membership before the host can rewrite the input. The bulk
    // helper uses the same snapshot for every independently transformed row.
    let create_client_supplied = capture_client_supplied(&create_client_supplied, quote! { input });
    let update_client_supplied = capture_client_supplied(&update_client_supplied, quote! { input });

    let update_assignments_shared_with_graphql = update_field_checks_graphql.len()
        == update_field_checks_repo.len()
        && update_field_checks_graphql
            .iter()
            .zip(&update_field_checks_repo)
            .all(|(graphql, repo)| graphql.to_string() == repo.to_string())
        && !update_field_checks_repo.iter().any(|tokens| {
            contains_question_mark(tokens.clone())
                || first_identifier_in(tokens.clone(), &["return"], &[]).is_some()
        });
    let update_assignments_graphql_helper = if update_assignments_shared_with_graphql {
        quote! {}
    } else {
        quote! {
            #[doc(hidden)]
            #[allow(dead_code, unused_imports, unused_variables, clippy::ptr_arg)]
            fn __gom_push_update_assignments_graphql(
                input: &#update_input,
                set_clauses: &mut ::std::vec::Vec<::std::string::String>,
                changed_fields: &mut ::std::vec::Vec<&'static str>,
                values: &mut ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>,
            ) -> ::graphql_orm::async_graphql::Result<()> {
                use ::graphql_orm::graphql::orm::{DatabaseEntity, EntityQuery, FromSqlRow, SqlValue};
                #(#update_field_checks_graphql)*
                ::std::result::Result::Ok(())
            }
        }
    };
    let update_assignment_helpers = quote! {
        impl #struct_name {
            #[doc(hidden)]
            #[allow(dead_code, unused_imports, unused_variables, clippy::ptr_arg)]
            fn __gom_push_update_assignments(
                input: &#update_input,
                set_clauses: &mut ::std::vec::Vec<::std::string::String>,
                changed_fields: &mut ::std::vec::Vec<&'static str>,
                values: &mut ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>,
            ) -> ::graphql_orm::Result<()> {
                use ::graphql_orm::graphql::orm::{DatabaseEntity, EntityQuery, FromSqlRow, SqlValue};
                #(#update_field_checks_repo)*
                ::std::result::Result::Ok(())
            }

            #update_assignments_graphql_helper

            #[doc(hidden)]
            #[allow(dead_code)]
            const __GOM_UPDATE_FIELDS: &'static [
                ::graphql_orm::graphql::orm::GeneratedUpdateField<#update_input>
            ] = &[#(#shared_update_fields),*];
        }
    };
    let update_assignments_repo_call = quote! {
        #struct_name::__gom_push_update_assignments(
            &input,
            &mut set_clauses,
            &mut changed_fields,
            &mut values,
        )?;
    };
    let update_assignments_graphql_call = if update_assignments_shared_with_graphql {
        // The shared list has no fallible conversion, so this cannot fail today.
        // If it ever does, the error is sanitized like every other database
        // error of the resolver, not rendered through `Display`.
        quote! {
            #struct_name::__gom_push_update_assignments(
                &input,
                &mut set_clauses,
                &mut changed_fields,
                &mut values,
            )
            .map_err(::graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
        }
    } else {
        quote! {
            #struct_name::__gom_push_update_assignments_graphql(
                &input,
                &mut set_clauses,
                &mut changed_fields,
                &mut values,
            )?;
        }
    };

    let current_updated_at_expr = crate::entity::current_updated_at_expr(backend, fields)?;
    let updated_at_col_quoted = backend_delimit_identifier(backend, "updated_at");
    let mut updated_at_meta = None;
    for field in fields {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        let meta = parse_field_metadata(field)?;
        if meta
            .timestamp_behavior(&ident.to_string())
            .update_updated_at
        {
            updated_at_meta = Some(meta);
            break;
        }
    }
    let has_updated_at_column = updated_at_meta.is_some();
    let upsert_clock_expr = match updated_at_meta {
        Some(meta) if meta.time_offset_datetime || meta.mssql_type.is_some() => {
            Some(current_updated_at_expr)
        }
        // Unmapped fields retain the historical upsert clock.
        Some(_) => Some(crate::backend::backend_current_epoch_expr(backend)),
        None => None,
    };
    let upsert_clock = match upsert_clock_expr {
        Some(expr) => quote! { ::std::option::Option::Some(#expr) },
        None => quote! { ::std::option::Option::None },
    };

    let updated_at_set_lit = format!("{updated_at_col_quoted} = {current_updated_at_expr}");
    let implicit_updated_at = if has_updated_at_column {
        quote! {
            set_clauses.push(::std::string::String::from(#updated_at_set_lit));
        }
    } else {
        quote! {}
    };
    let repository_updated_at = implicit_updated_at.clone();
    let graphql_updated_at = implicit_updated_at;

    if upsert_config.is_some() && upsert_update_columns.is_empty() && !has_updated_at_column {
        return Err(syn::Error::new(
            struct_name.span(),
            "graphql_entity upsert requires at least one updatable field or an updated_at column",
        ));
    }

    // Build INSERT SQL template with backend-native placeholders (`?`, `$1..$N`, `@P1..@PN`).
    let client_generated_pk = auto_generated_pk && !mssql_identity_pk;
    let mut placeholder_index = 1usize;
    let mut next_placeholder = || {
        let current = placeholder_index;
        placeholder_index += 1;
        backend_placeholder(backend, current)
    };
    let mut upsert_insert_columns: Vec<String> = Vec::new();
    let mut upsert_insert_values: Vec<String> = Vec::new();
    let mut upsert_insert_values_numbered: Vec<String> = Vec::new();
    if client_generated_pk {
        upsert_insert_columns.push(pk_column.to_string());
        upsert_insert_values.push("?".to_string());
        upsert_insert_values_numbered.push(next_placeholder());
    }
    upsert_insert_columns.extend(insert_default_columns.iter().cloned());
    upsert_insert_values.extend(insert_default_exprs.iter().cloned());
    upsert_insert_values_numbered.extend(insert_default_exprs.iter().cloned());
    upsert_insert_columns.extend(insert_columns.iter().cloned());
    upsert_insert_values.extend(insert_value_exprs.iter().cloned());
    for expr in &insert_value_exprs {
        let placeholder = next_placeholder();
        upsert_insert_values_numbered.push(expr.replacen('?', &placeholder, 1));
    }
    let insert_sql = if mssql_identity_pk {
        let object_path = crate::backend::mssql_nstring_literal(
            &crate::backend::mssql_object_id_path(sql_table_name),
        );
        let pk_col_name = crate::backend::mssql_nstring_literal(
            &crate::backend::identifier_part_name(BackendKind::Mssql, pk_column),
        );
        let base = if upsert_insert_columns.is_empty() {
            format!("INSERT INTO {sql_table_name} DEFAULT VALUES")
        } else {
            format!(
                "INSERT INTO {} ({}) VALUES ({})",
                sql_table_name,
                upsert_insert_columns
                    .iter()
                    .map(|column| backend_render_identifier_path(backend, column))
                    .collect::<Vec<_>>()
                    .join(", "),
                upsert_insert_values_numbered.join(", ")
            )
        };
        format!(
            "IF COALESCE(COLUMNPROPERTY(OBJECT_ID({object_path}), {pk_col_name}, 'IsIdentity'), 0) <> 1 THROW 50000, N'graphql-orm: declared mssql_identity primary key is not an IDENTITY column', 1; {base}; SELECT CAST(SCOPE_IDENTITY() AS BIGINT) AS [__gom_identity]"
        )
    } else {
        format!(
            "INSERT INTO {} ({}) VALUES ({})",
            sql_table_name,
            upsert_insert_columns
                .iter()
                .map(|column| backend_render_identifier_path(backend, column))
                .collect::<Vec<_>>()
                .join(", "),
            upsert_insert_values_numbered.join(", ")
        )
    };
    let create_mutation_fields = if client_generated_pk {
        let mut fields = vec![pk_column.to_string()];
        fields.extend(insert_columns.iter().cloned());
        fields
    } else {
        insert_columns.clone()
    };
    let create_mutation_field_literals: Vec<syn::LitStr> = create_mutation_fields
        .iter()
        .map(|field| syn::LitStr::new(field, struct_name.span()))
        .collect();
    let created_pk_init = if mssql_identity_pk {
        quote! {
            let created_pk: #pk_type_ty = 0;
        }
    } else if client_generated_pk {
        if pk_is_uuid {
            quote! {
                let created_pk = ::graphql_orm::uuid::Uuid::new_v4();
            }
        } else {
            quote! {
                let created_pk = ::graphql_orm::uuid::Uuid::new_v4().to_string();
            }
        }
    } else {
        quote! {
            let created_pk = input.#pk_field.clone();
        }
    };
    let prepend_pk_bind = if client_generated_pk {
        quote! {
            bind_values.push(#created_pk_value);
        }
    } else {
        quote! {}
    };
    let upsert_change_field_literals: Vec<syn::LitStr> = upsert_change_fields
        .iter()
        .map(|field| syn::LitStr::new(field, struct_name.span()))
        .collect();
    let upsert_update_column_literals: Vec<syn::LitStr> = upsert_update_columns
        .iter()
        .map(|field| {
            syn::LitStr::new(
                &backend_render_identifier_path(backend, field),
                struct_name.span(),
            )
        })
        .collect();
    let upsert_insert_column_literals: Vec<syn::LitStr> = upsert_insert_columns
        .iter()
        .map(|field| {
            syn::LitStr::new(
                &backend_render_identifier_path(backend, field),
                struct_name.span(),
            )
        })
        .collect();
    let upsert_insert_value_literals: Vec<syn::LitStr> = upsert_insert_values
        .iter()
        .map(|field| syn::LitStr::new(field, struct_name.span()))
        .collect();
    let upsert_conflict_column_literals: Vec<syn::LitStr> = upsert_config
        .as_ref()
        .map(|config| {
            config
                .fields
                .iter()
                .map(|field| syn::LitStr::new(&field.db_column, struct_name.span()))
                .collect()
        })
        .unwrap_or_default();

    // Generate match arms for searchable fields (used in search_similar)
    let searchable_field_arms: Vec<proc_macro2::TokenStream> = string_filterable_fields
        .iter()
        .map(|(field_name, is_option)| {
            let field_str = field_name.to_string();
            if *is_option {
                quote! {
                    #field_str => entity.#field_name.as_deref(),
                }
            } else {
                quote! {
                    #field_str => ::std::option::Option::Some(entity.#field_name.as_str()),
                }
            }
        })
        .collect();

    let searchable_field_match = if searchable_field_arms.is_empty() {
        quote! { ::std::option::Option::None }
    } else {
        quote! {
            match field {
                #(#searchable_field_arms)*
                _ => ::std::option::Option::None,
            }
        }
    };
    Ok(WriteFieldsPlan {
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
    })
}
