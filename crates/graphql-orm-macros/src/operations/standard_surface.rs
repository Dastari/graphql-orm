use quote::quote;

pub(super) struct NonFullWriteSurfaceInput<'a> {
    pub(super) operation_metadata_impl: &'a proc_macro2::TokenStream,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) managed_version_helper_methods: &'a proc_macro2::TokenStream,
    pub(super) key_type_definition: &'a proc_macro2::TokenStream,
    pub(super) query_connection: &'a proc_macro2::TokenStream,
    pub(super) search_connection_definitions: &'a proc_macro2::TokenStream,
    pub(super) aggregate_definitions: &'a proc_macro2::TokenStream,
    pub(super) authorized_keyset_definitions: &'a proc_macro2::TokenStream,
    pub(super) query_root: &'a proc_macro2::TokenStream,
    pub(super) key_condition_method: &'a proc_macro2::TokenStream,
    pub(super) pool_type: &'a proc_macro2::TokenStream,
    pub(super) where_input: &'a syn::Ident,
    pub(super) order_by_input: &'a syn::Ident,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) search_repository_method: &'a proc_macro2::TokenStream,
    pub(super) keyset_repository_methods: &'a proc_macro2::TokenStream,
    pub(super) search_rebuild_methods: &'a proc_macro2::TokenStream,
    pub(super) read_repository_key_methods: &'a proc_macro2::TokenStream,
    pub(super) append_only_surface: &'a proc_macro2::TokenStream,
    pub(super) retention_surface: &'a proc_macro2::TokenStream,
    pub(super) composite_mutation_surface: &'a proc_macro2::TokenStream,
    pub(super) set_delete_model_impl: &'a proc_macro2::TokenStream,
    pub(super) composite_write_stubs: &'a proc_macro2::TokenStream,
    pub(super) readonly_composite_changed: &'a proc_macro2::TokenStream,
    pub(super) computed_field_invalidation_target: &'a Option<proc_macro2::TokenStream>,
}

pub(super) fn emit_non_full_write_surface(
    args: NonFullWriteSurfaceInput<'_>,
) -> proc_macro2::TokenStream {
    let NonFullWriteSurfaceInput {
        operation_metadata_impl,
        struct_name,
        managed_version_helper_methods,
        key_type_definition,
        query_connection,
        search_connection_definitions,
        aggregate_definitions,
        authorized_keyset_definitions,
        query_root,
        key_condition_method,
        pool_type,
        where_input,
        order_by_input,
        backend_marker,
        search_repository_method,
        keyset_repository_methods,
        search_rebuild_methods,
        read_repository_key_methods,
        append_only_surface,
        retention_surface,
        composite_mutation_surface,
        set_delete_model_impl,
        composite_write_stubs,
        readonly_composite_changed,
        computed_field_invalidation_target,
    } = args;
    quote! {
            #operation_metadata_impl

            impl #struct_name {
                #managed_version_helper_methods
            }

            // ============================================================================
            // Connection/Edge Types (for pagination)
            // ============================================================================

            #key_type_definition

            #query_connection

            #search_connection_definitions
            #aggregate_definitions
            #authorized_keyset_definitions

            // ============================================================================
            // Query Struct
            // ============================================================================

            #query_root

            impl #struct_name {
                #key_condition_method

                pub fn query<'a>(pool: &'a #pool_type) -> ::graphql_orm::graphql::orm::FindQuery<'a, Self, #where_input, #order_by_input, #backend_marker> {
                    ::graphql_orm::graphql::orm::FindQuery::new(pool)
                }

                #search_repository_method
                #keyset_repository_methods
                #search_rebuild_methods

                #read_repository_key_methods

                pub fn count_query<'a>(pool: &'a #pool_type) -> ::graphql_orm::graphql::orm::EntityCountQuery<'a, Self, #where_input, #backend_marker> {
                    ::graphql_orm::graphql::orm::EntityCountQuery::new(pool)
                }
            }

            #append_only_surface
            #retention_surface
            #composite_mutation_surface
            #set_delete_model_impl
            #composite_write_stubs
            #readonly_composite_changed
            #computed_field_invalidation_target
    }
}

pub(super) struct StandardMutationObjectsInput<'a> {
    pub(super) mutations_disabled: bool,
    pub(super) result_type_str: &'a str,
    pub(super) field_case_rule: &'a str,
    pub(super) result_type: &'a syn::Ident,
    pub(super) result_error_code_field: &'a proc_macro2::TokenStream,
    pub(super) entity_result_field_name: &'a str,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) changed_event_str: &'a str,
    pub(super) changed_event: &'a syn::Ident,
    pub(super) change_kind_field_name: &'a str,
    pub(super) pk_type: &'a proc_macro2::TokenStream,
    pub(super) source_entity_field_name: &'a str,
    pub(super) source_id_field_name: &'a str,
    pub(super) result_error_code_none: &'a proc_macro2::TokenStream,
    pub(super) refusal_error_code: &'a proc_macro2::TokenStream,
    pub(super) result_error_code_from_graphql: &'a proc_macro2::TokenStream,
    pub(super) rejected_error_code: &'a proc_macro2::TokenStream,
    pub(super) result_error_code_get: &'a proc_macro2::TokenStream,
    pub(super) delete_many_result_type_str: &'a str,
    pub(super) delete_many_result_type: &'a syn::Ident,
    pub(super) deleted_count_field_name: &'a str,
    pub(super) update_many_result_type_str: &'a str,
    pub(super) update_many_result_type: &'a syn::Ident,
    pub(super) affected_count_field_name: &'a str,
    pub(super) omitted_mutation_root: &'a proc_macro2::TokenStream,
    pub(super) delete_adapter: &'a proc_macro2::TokenStream,
    pub(super) update_adapter: &'a proc_macro2::TokenStream,
    pub(super) mutations_struct: &'a syn::Ident,
    pub(super) create_method: &'a proc_macro2::TokenStream,
    pub(super) upsert_graphql_method: &'a proc_macro2::TokenStream,
    pub(super) update_method: &'a proc_macro2::TokenStream,
    pub(super) delete_graphql_method: &'a proc_macro2::TokenStream,
    pub(super) update_many_method: &'a proc_macro2::TokenStream,
    pub(super) delete_many_graphql_method: &'a proc_macro2::TokenStream,
}

pub(super) struct StandardMutationObjectsEmission {
    pub(super) result_object: proc_macro2::TokenStream,
    pub(super) changed_event_object: proc_macro2::TokenStream,
    pub(super) mutation_result_impl: proc_macro2::TokenStream,
    pub(super) bulk_results: proc_macro2::TokenStream,
    pub(super) mutation_root: proc_macro2::TokenStream,
}

pub(super) fn emit_standard_mutation_objects(
    args: StandardMutationObjectsInput<'_>,
) -> StandardMutationObjectsEmission {
    let StandardMutationObjectsInput {
        mutations_disabled,
        result_type_str,
        field_case_rule,
        result_type,
        result_error_code_field,
        entity_result_field_name,
        struct_name,
        changed_event_str,
        changed_event,
        change_kind_field_name,
        pk_type,
        source_entity_field_name,
        source_id_field_name,
        result_error_code_none,
        refusal_error_code,
        result_error_code_from_graphql,
        rejected_error_code,
        result_error_code_get,
        delete_many_result_type_str,
        delete_many_result_type,
        deleted_count_field_name,
        update_many_result_type_str,
        update_many_result_type,
        affected_count_field_name,
        omitted_mutation_root,
        delete_adapter,
        update_adapter,
        mutations_struct,
        create_method,
        upsert_graphql_method,
        update_method,
        delete_graphql_method,
        update_many_method,
        delete_many_graphql_method,
    } = args;
    let result_object = if mutations_disabled {
        quote! {}
    } else {
        crate::wrapper_object::wrapper_object(quote! {
        /// Mutation result for this entity.
        #[derive(Debug, Clone)]
        #[graphql(name = #result_type_str, rename_fields = #field_case_rule)]
        pub struct #result_type {
            pub success: bool,
            pub error: ::std::option::Option<::std::string::String>,
            #result_error_code_field
            #[graphql(name = #entity_result_field_name)]
            pub entity: ::std::option::Option<#struct_name>,
        }
        })
    };
    let changed_event_object = crate::wrapper_object::wrapper_object(quote! {
        /// Subscription change event for this entity.
        #[derive(Debug, Clone, ::graphql_orm::serde::Serialize, ::graphql_orm::serde::Deserialize)]
        #[serde(crate = "::graphql_orm::serde")]
        #[graphql(name = #changed_event_str, rename_fields = #field_case_rule)]
        pub struct #changed_event {
            pub action: ::graphql_orm::graphql::orm::ChangeAction,
            #[graphql(name = #change_kind_field_name)]
            pub change_kind: ::graphql_orm::graphql::orm::ChangeKind,
            pub id: #pk_type,
            #[graphql(name = #source_entity_field_name)]
            pub source_entity: ::std::option::Option<::std::string::String>,
            #[graphql(name = #source_id_field_name)]
            pub source_id: ::std::option::Option<::std::string::String>,
            pub path: ::std::vec::Vec<::std::string::String>,
            #[graphql(name = #entity_result_field_name)]
            pub entity: ::std::option::Option<#struct_name>,
        }
    });
    let mutation_result_impl = if mutations_disabled {
        quote! {}
    } else {
        quote! {
        impl #result_type {
            /// Create a successful result with the entity
            pub fn ok(entity: #struct_name) -> Self {
                Self { success: true, error: ::std::option::Option::None, #result_error_code_none entity: ::std::option::Option::Some(entity) }
            }
            /// Create an error result
            pub fn err(msg: impl ::std::convert::Into<::std::string::String>) -> Self {
                Self { success: false, error: ::std::option::Option::Some(msg.into()), #result_error_code_none entity: ::std::option::Option::None }
            }
            /// A refusal that wrote nothing, with its code under `mutation_error_codes`.
            #[doc(hidden)]
            pub fn __gom_refusal(code: ::graphql_orm::graphql::errors::OrmErrorCode, msg: impl ::std::convert::Into<::std::string::String>) -> Self {
                #[allow(unused_mut)]
                let mut result = Self::err(msg);
                #refusal_error_code
                result
            }
            /// A rolled-back write's safe message, with its code under `mutation_error_codes`.
            #[doc(hidden)]
            pub fn __gom_from_graphql_error(error: ::graphql_orm::async_graphql::Error) -> Self {
                #[allow(unused_mut)]
                let mut result = Self::err(error.message.clone());
                #result_error_code_from_graphql
                result
            }
            /// A refusal carried from another step with its already rendered
            /// code, kept under `mutation_error_codes`.
            #[doc(hidden)]
            pub fn __gom_rejected(msg: impl ::std::convert::Into<::std::string::String>, code: ::std::option::Option<::std::string::String>) -> Self {
                #[allow(unused_mut)]
                let mut result = Self::err(msg);
                #rejected_error_code
                result
            }
            /// This result's `errorCode` under `mutation_error_codes`, else `None`.
            #[doc(hidden)]
            pub fn __gom_error_code(&self) -> ::std::option::Option<::std::string::String> {
                #result_error_code_get
            }
            /// A committed delete, which returns no entity.
            #[doc(hidden)]
            pub fn __gom_deleted() -> Self {
                Self { success: true, error: ::std::option::Option::None, #result_error_code_none entity: ::std::option::Option::None }
            }
        }
        }
    };
    let bulk_results = if mutations_disabled {
        quote! {}
    } else {
        let delete_many_result_object = crate::wrapper_object::wrapper_object(quote! {
            /// Result of bulk delete by Where filter
            #[derive(Debug, Clone)]
            #[graphql(name = #delete_many_result_type_str, rename_fields = #field_case_rule)]
            pub struct #delete_many_result_type {
                pub success: bool,
                /// Failures after commit; success and count still describe the committed write.
                pub notification_errors: ::std::option::Option<::std::vec::Vec<::graphql_orm::graphql::orm::NotificationError>>,
                pub error: ::std::option::Option<::std::string::String>,
                /// Application refusal code, or the safe database error category.
                pub error_code: ::std::option::Option<::std::string::String>,
                #[graphql(name = #deleted_count_field_name)]
                pub deleted_count: i64,
            }
        });
        let update_many_result_object = crate::wrapper_object::wrapper_object(quote! {
            /// Result of bulk update by Where filter
            #[derive(Debug, Clone)]
            #[graphql(name = #update_many_result_type_str, rename_fields = #field_case_rule)]
            pub struct #update_many_result_type {
                pub success: bool,
                /// Failures after commit; success and count still describe the committed write.
                pub notification_errors: ::std::option::Option<::std::vec::Vec<::graphql_orm::graphql::orm::NotificationError>>,
                pub error: ::std::option::Option<::std::string::String>,
                /// Application refusal code, or the safe database error category.
                pub error_code: ::std::option::Option<::std::string::String>,
                #[graphql(name = #affected_count_field_name)]
                pub affected_count: i64,
            }
        });
        quote! {
        #delete_many_result_object

        impl #delete_many_result_type {
            pub fn ok(deleted_count: i64) -> Self {
                Self { notification_errors: ::std::option::Option::None, success: true, error: ::std::option::Option::None, error_code: ::std::option::Option::None, deleted_count }
            }
            pub fn err(msg: impl ::std::convert::Into<::std::string::String>) -> Self {
                Self { notification_errors: ::std::option::Option::None, success: false, error: ::std::option::Option::Some(msg.into()), error_code: ::std::option::Option::None, deleted_count: 0 }
            }
            /// Create a refusal payload preserving the GraphQL message and string code.
            pub fn from_graphql_error(error: ::graphql_orm::async_graphql::Error) -> Self {
                let error_code = error.extensions.as_ref().and_then(|ext| ext.get("code")).and_then(|value| match value {
                    ::graphql_orm::async_graphql::Value::String(code) => ::std::option::Option::Some(code.clone()),
                    _ => ::std::option::Option::None,
                });
                Self { error_code, ..Self::err(error.message) }
            }
            /// A refusal that wrote nothing; its code is kept under `mutation_error_codes`.
            #[doc(hidden)]
            pub fn __gom_refusal(code: ::graphql_orm::graphql::errors::OrmErrorCode, msg: impl ::std::convert::Into<::std::string::String>) -> Self {
                #[allow(unused_mut)]
                let mut result = Self::err(msg);
                #refusal_error_code
                result
            }

        }

        #update_many_result_object

        impl #update_many_result_type {
            pub fn ok(affected_count: i64) -> Self {
                Self { notification_errors: ::std::option::Option::None, success: true, error: ::std::option::Option::None, error_code: ::std::option::Option::None, affected_count }
            }
            pub fn err(msg: impl ::std::convert::Into<::std::string::String>) -> Self {
                Self { notification_errors: ::std::option::Option::None, success: false, error: ::std::option::Option::Some(msg.into()), error_code: ::std::option::Option::None, affected_count: 0 }
            }
            /// Create a refusal payload preserving the GraphQL message and string code.
            pub fn from_graphql_error(error: ::graphql_orm::async_graphql::Error) -> Self {
                let error_code = error.extensions.as_ref().and_then(|ext| ext.get("code")).and_then(|value| match value {
                    ::graphql_orm::async_graphql::Value::String(code) => ::std::option::Option::Some(code.clone()),
                    _ => ::std::option::Option::None,
                });
                Self { error_code, ..Self::err(error.message) }
            }
            /// A refusal that wrote nothing; its code is kept under `mutation_error_codes`.
            #[doc(hidden)]
            pub fn __gom_refusal(code: ::graphql_orm::graphql::errors::OrmErrorCode, msg: impl ::std::convert::Into<::std::string::String>) -> Self {
                #[allow(unused_mut)]
                let mut result = Self::err(msg);
                #refusal_error_code
                result
            }

        }
        }
    };
    let mutation_root = if mutations_disabled {
        omitted_mutation_root.clone()
    } else {
        quote! {
        #delete_adapter
        #update_adapter

        /// Generated mutations for this entity
        #[derive(Default)]
        pub struct #mutations_struct;

        #[::graphql_orm::async_graphql::Object]
        impl #mutations_struct {
            #create_method

            #upsert_graphql_method

            #update_method

            #delete_graphql_method
            #update_many_method

            #delete_many_graphql_method

        }
        }
    };
    StandardMutationObjectsEmission {
        result_object,
        changed_event_object,
        mutation_result_impl,
        bulk_results,
        mutation_root,
    }
}

pub(super) struct StandardWriteSurfaceInput<'a> {
    pub(super) operation_metadata_impl: &'a proc_macro2::TokenStream,
    pub(super) key_type_definition: &'a proc_macro2::TokenStream,
    pub(super) query_connection: &'a proc_macro2::TokenStream,
    pub(super) search_connection_definitions: &'a proc_macro2::TokenStream,
    pub(super) create_input: &'a syn::Ident,
    pub(super) create_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) update_input: &'a syn::Ident,
    pub(super) update_input_fields: &'a [proc_macro2::TokenStream],
    pub(super) update_assignment_helpers: &'a proc_macro2::TokenStream,
    pub(super) create_input_definition: &'a proc_macro2::TokenStream,
    pub(super) nested_child_definition: &'a proc_macro2::TokenStream,
    pub(super) shared_create_field_descriptor: &'a proc_macro2::TokenStream,
    pub(super) update_input_definition: &'a proc_macro2::TokenStream,
    pub(super) result_object: &'a proc_macro2::TokenStream,
    pub(super) mutation_result_impl: &'a proc_macro2::TokenStream,
    pub(super) upsert_result_definition: &'a proc_macro2::TokenStream,
    pub(super) principal_key_assertions: &'a proc_macro2::TokenStream,
    pub(super) changed_event_object: &'a proc_macro2::TokenStream,
    pub(super) changed_frame_object: &'a proc_macro2::TokenStream,
    pub(super) bulk_results: &'a proc_macro2::TokenStream,
    pub(super) aggregate_definitions: &'a proc_macro2::TokenStream,
    pub(super) authorized_keyset_definitions: &'a proc_macro2::TokenStream,
    pub(super) query_root: &'a proc_macro2::TokenStream,
    pub(super) mutation_root: &'a proc_macro2::TokenStream,
    pub(super) generated_subscription_surface: &'a proc_macro2::TokenStream,
    pub(super) computed_field_invalidation_target: &'a Option<proc_macro2::TokenStream>,
    pub(super) struct_name: &'a syn::Ident,
    pub(super) key_condition_method: &'a proc_macro2::TokenStream,
    pub(super) backend_marker: &'a proc_macro2::TokenStream,
    pub(super) changed_event: &'a syn::Ident,
    pub(super) pk_field: &'a syn::Ident,
    pub(super) emit_subscription_witness: &'a proc_macro2::TokenStream,
    pub(super) subscription_key_method: &'a proc_macro2::TokenStream,
    pub(super) propagated_subscription_emitter: &'a proc_macro2::TokenStream,
    pub(super) generated_propagation_driver: &'a proc_macro2::TokenStream,
    pub(super) search_write_maintenance: &'a proc_macro2::TokenStream,
    pub(super) pk_id_for_entity: &'a proc_macro2::TokenStream,
    pub(super) queue_subscription_witness: &'a proc_macro2::TokenStream,
    pub(super) propagation_visited_seed: &'a proc_macro2::TokenStream,
    pub(super) entity_name_lit: &'a str,
    pub(super) pk_type_ty: &'a syn::Type,
    pub(super) pk_bind_value_ref: &'a proc_macro2::TokenStream,
    pub(super) upsert_helper_methods: &'a proc_macro2::TokenStream,
    pub(super) cas_helper_methods: &'a proc_macro2::TokenStream,
    pub(super) single_bounded_helper_methods: &'a proc_macro2::TokenStream,
    pub(super) where_input: &'a syn::Ident,
    pub(super) upsert_repository_method: &'a proc_macro2::TokenStream,
    pub(super) single_bounded_repository_methods: &'a proc_macro2::TokenStream,
    pub(super) pool_type: &'a proc_macro2::TokenStream,
    pub(super) order_by_input: &'a syn::Ident,
    pub(super) search_repository_method: &'a proc_macro2::TokenStream,
    pub(super) keyset_repository_methods: &'a proc_macro2::TokenStream,
    pub(super) search_rebuild_methods: &'a proc_macro2::TokenStream,
    pub(super) read_repository_key_methods: &'a proc_macro2::TokenStream,
    pub(super) searchable_field_match: &'a proc_macro2::TokenStream,
    pub(super) insert_sql: &'a str,
    pub(super) create_mutation_field_literals: &'a [syn::LitStr],
    pub(super) managed_version_column_option: &'a proc_macro2::TokenStream,
    pub(super) has_notify_handler: bool,
    pub(super) pk_id_for_ref: &'a proc_macro2::TokenStream,
    pub(super) created_pk_init: &'a proc_macro2::TokenStream,
    pub(super) prepend_pk_bind: &'a proc_macro2::TokenStream,
    pub(super) insert_binds_repo: &'a [proc_macro2::TokenStream],
    pub(super) repository_create_temporal_checks: &'a [proc_macro2::TokenStream],
    pub(super) update_input_checks: &'a [proc_macro2::TokenStream],
    pub(super) update_client_supplied: &'a proc_macro2::TokenStream,
    pub(super) principal_key_update_reset: &'a proc_macro2::TokenStream,
    pub(super) update_assignments_repo_call: &'a proc_macro2::TokenStream,
    pub(super) repository_updated_at: &'a proc_macro2::TokenStream,
    pub(super) repository_version_assignment: &'a proc_macro2::TokenStream,
    pub(super) upsert_trait_impl: &'a proc_macro2::TokenStream,
    pub(super) single_bounded_trait_impls: &'a proc_macro2::TokenStream,
    pub(super) set_delete_model_impl: &'a proc_macro2::TokenStream,
    pub(super) retention_surface: &'a proc_macro2::TokenStream,
    pub(super) cas_trait_impl: &'a proc_macro2::TokenStream,
    pub(super) keyset_trait_impl: &'a proc_macro2::TokenStream,
    pub(super) managed_version_helper_methods: &'a proc_macro2::TokenStream,
    pub(super) dependent_deletes_impl: &'a proc_macro2::TokenStream,
}

pub(super) fn emit_standard_write_surface(
    args: StandardWriteSurfaceInput<'_>,
) -> proc_macro2::TokenStream {
    let StandardWriteSurfaceInput {
        operation_metadata_impl,
        key_type_definition,
        query_connection,
        search_connection_definitions,
        create_input,
        create_input_fields,
        update_input,
        update_input_fields,
        update_assignment_helpers,
        create_input_definition,
        nested_child_definition,
        shared_create_field_descriptor,
        update_input_definition,
        result_object,
        mutation_result_impl,
        upsert_result_definition,
        principal_key_assertions,
        changed_event_object,
        changed_frame_object,
        bulk_results,
        aggregate_definitions,
        authorized_keyset_definitions,
        query_root,
        mutation_root,
        generated_subscription_surface,
        computed_field_invalidation_target,
        struct_name,
        key_condition_method,
        backend_marker,
        changed_event,
        pk_field,
        emit_subscription_witness,
        subscription_key_method,
        propagated_subscription_emitter,
        generated_propagation_driver,
        search_write_maintenance,
        pk_id_for_entity,
        queue_subscription_witness,
        propagation_visited_seed,
        entity_name_lit,
        pk_type_ty,
        pk_bind_value_ref,
        upsert_helper_methods,
        cas_helper_methods,
        single_bounded_helper_methods,
        where_input,
        upsert_repository_method,
        single_bounded_repository_methods,
        pool_type,
        order_by_input,
        search_repository_method,
        keyset_repository_methods,
        search_rebuild_methods,
        read_repository_key_methods,
        searchable_field_match,
        insert_sql,
        create_mutation_field_literals,
        managed_version_column_option,
        has_notify_handler,
        pk_id_for_ref,
        created_pk_init,
        prepend_pk_bind,
        insert_binds_repo,
        repository_create_temporal_checks,
        update_input_checks,
        update_client_supplied,
        principal_key_update_reset,
        update_assignments_repo_call,
        repository_updated_at,
        repository_version_assignment,
        upsert_trait_impl,
        single_bounded_trait_impls,
        set_delete_model_impl,
        retention_surface,
        cas_trait_impl,
        keyset_trait_impl,
        managed_version_helper_methods,
        dependent_deletes_impl,
    } = args;
    quote! {
        #operation_metadata_impl

        // ============================================================================
        // Connection/Edge Types (for pagination)
        // ============================================================================

        #key_type_definition

        #query_connection

        #search_connection_definitions

        // ============================================================================
        // Create/Update Input Types
        // ============================================================================

        /// Input for creating an entity.
        #[derive(Clone, Debug)]
        pub struct #create_input {
            #(#create_input_fields)*
        }

        /// Input for updating an entity.
        #[derive(Clone, Debug, Default)]
        pub struct #update_input {
            #(#update_input_fields)*
        }

        #update_assignment_helpers

        #create_input_definition
        #nested_child_definition
        #shared_create_field_descriptor

        #update_input_definition

        #result_object

        #mutation_result_impl

        #upsert_result_definition

        #principal_key_assertions

        #changed_event_object

        #changed_frame_object

        #bulk_results

        // ============================================================================
        // Query Struct
        // ============================================================================

        #aggregate_definitions
            #authorized_keyset_definitions

        #query_root

        // ============================================================================
        // Mutation Struct
        // ============================================================================

        #mutation_root

        // ============================================================================
        // Subscription Struct
        // ============================================================================

        #generated_subscription_surface
        #computed_field_invalidation_target

        // ============================================================================
        // Repository Trait Implementation
        // ============================================================================

        /// Repository implementation for this entity
        ///
        /// Provides static async methods for common database operations.
        impl #struct_name {
            #[doc(hidden)]
            fn __gom_runtime_error(message: impl ::std::convert::Into<::std::string::String>) -> ::graphql_orm::sqlx::Error {
                ::graphql_orm::sqlx::Error::Protocol(message.into())
            }

            #key_condition_method

            #[doc(hidden)]
            fn __gom_emit_changed_event(
                db: &::graphql_orm::db::Database<#backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                entity: ::std::option::Option<&Self>,
            ) {
                if let ::std::option::Option::Some(entity) = entity {
                    let event = #changed_event {
                        action,
                        change_kind: ::graphql_orm::graphql::orm::ChangeKind::Direct,
                        id: entity.#pk_field.clone(),
                        source_entity: ::std::option::Option::None,
                        source_id: ::std::option::Option::None,
                        path: ::std::vec::Vec::new(),
                        entity: ::std::option::Option::Some(entity.clone()),
                    };
                    db.emit_event(event.clone());
                    #emit_subscription_witness
                }
            }

            #subscription_key_method
            #propagated_subscription_emitter

            #generated_propagation_driver

            #[doc(hidden)]
            async fn __gom_queue_changed_event(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                entity: ::std::option::Option<&Self>,
            ) -> ::graphql_orm::Result<()> {
                if let ::std::option::Option::Some(entity) = entity {
                    #search_write_maintenance
                    let source_id = #pk_id_for_entity;
                    let event = #changed_event {
                        action,
                        change_kind: ::graphql_orm::graphql::orm::ChangeKind::Direct,
                        id: entity.#pk_field.clone(),
                        source_entity: ::std::option::Option::None,
                        source_id: ::std::option::Option::None,
                        path: ::std::vec::Vec::new(),
                        entity: ::std::option::Option::Some(entity.clone()),
                    };
                    hook_ctx.queue_event(event.clone());
                    #queue_subscription_witness
                    #propagation_visited_seed
                    Self::__gom_propagate_changed_event(
                        hook_ctx,
                        action,
                        entity,
                        #entity_name_lit,
                        &source_id,
                        ::std::vec::Vec::new(),
                        &mut visited,
                        &[],
                    ).await?;
                }
                ::std::result::Result::Ok(())
            }

            #[doc(hidden)]
            fn __gom_capture_entity_state(
                entity: &Self,
            ) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::EntityState> {
                ::graphql_orm::graphql::orm::entity_state_for_entity(entity)
            }

            #[doc(hidden)]
            #[allow(clippy::ptr_arg)]
            pub(crate) async fn __gom_fetch_by_id_on(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &#pk_type_ty,
            ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                if hook_ctx.transaction_mode() == ::graphql_orm::graphql::orm::TransactionMode::ReadSnapshot {
                    return hook_ctx.__gom_read_snapshot_key::<Self>(&Self::__gom_key_values(id)).await;
                }
                Self::__gom_fetch_by_id_locking(
                    hook_ctx,
                    id,
                    ::graphql_orm::__private::repository_write::RowLockMode::ForUpdate,
                )
                .await
            }

            // PostgreSQL `SELECT ... FOR UPDATE` returns a row only when it also passes the
            // table's UPDATE policy. A transaction already holds the lock on a row it has just
            // inserted, so the read-back of a created row takes no lock: it then needs the
            // SELECT policy alone, as an append-only entity declares.
            #[doc(hidden)]
            #[allow(clippy::ptr_arg)]
            pub(crate) async fn __gom_fetch_created_by_id_on(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &#pk_type_ty,
            ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                Self::__gom_fetch_by_id_locking(
                    hook_ctx,
                    id,
                    ::graphql_orm::__private::repository_write::RowLockMode::CreatedRowReadback,
                )
                .await
            }

            #[doc(hidden)]
            #[allow(clippy::ptr_arg)]
            async fn __gom_fetch_by_id_locking(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &#pk_type_ty,
                lock_mode: ::graphql_orm::__private::repository_write::RowLockMode,
            ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                Self::__gom_fetch_by_bound_id(hook_ctx, #pk_bind_value_ref, lock_mode).await
            }

            #[doc(hidden)]
            async fn __gom_fetch_by_bound_id(
                hook_ctx: &mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                key: ::graphql_orm::graphql::orm::SqlValue,
                lock_mode: ::graphql_orm::__private::repository_write::RowLockMode,
            ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                ::graphql_orm::__private::repository_write::__fetch_by_bound_id::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    key,
                    lock_mode,
                )
                .await
            }

            #[doc(hidden)]
            async fn __gom_insert_with_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                input: #create_input,
            ) -> ::graphql_orm::Result<Self> {
                ::graphql_orm::__private::repository_write::__insert_in_context::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    input,
                )
                .await
            }

            #upsert_helper_methods
            #cas_helper_methods
            #single_bounded_helper_methods

            #[doc(hidden)]
            async fn __gom_update_by_id_with_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &#pk_type_ty,
                input: #update_input,
            ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                ::graphql_orm::__private::repository_write::__update_by_id_in_context::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    id,
                    input,
                )
                .await
            }

            #[doc(hidden)]
            async fn __gom_update_where_with_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                where_input: #where_input,
                input: #update_input,
            ) -> ::graphql_orm::Result<i64> {
                ::graphql_orm::__private::repository_write::__update_where_in_context::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    where_input,
                    input,
                )
                .await
            }

            #[doc(hidden)]
            async fn __gom_delete_by_id_with_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &#pk_type_ty,
            ) -> ::graphql_orm::Result<bool> {
                ::graphql_orm::__private::repository_write::__delete_by_id_in_context::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    id,
                )
                .await
            }

            #[doc(hidden)]
            async fn __gom_delete_where_with_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                where_input: #where_input,
            ) -> ::graphql_orm::Result<i64> {
                ::graphql_orm::__private::repository_write::__delete_where_in_context::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    hook_ctx,
                    where_input,
                )
                .await
            }

            /// Insert a new entity record using the generated create input.
            pub async fn insert<P>(
                provider: &P,
                input: #create_input,
            ) -> ::graphql_orm::Result<Self>
            where
                P: ::graphql_orm::graphql::orm::PoolProvider<#backend_marker> + ::std::any::Any,
            {
                ::graphql_orm::__private::repository_write::__insert::<Self, #backend_marker, P>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    provider,
                    input,
                )
                .await
            }

            /// Insert multiple entity records transactionally using the generated create input.
            pub async fn insert_many<I>(
                db: &::graphql_orm::db::Database<#backend_marker>,
                inputs: I,
            ) -> ::graphql_orm::Result<::std::vec::Vec<Self>>
            where
                I: ::std::iter::IntoIterator<Item = #create_input>,
            {
                ::graphql_orm::__private::repository_write::__insert_many::<Self, #backend_marker, I>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    inputs,
                )
                .await
            }

            #upsert_repository_method
            #single_bounded_repository_methods

            /// Find all entities matching the given filter
            pub fn query<'a>(pool: &'a #pool_type) -> ::graphql_orm::graphql::orm::FindQuery<'a, Self, #where_input, #order_by_input, #backend_marker> {
                ::graphql_orm::graphql::orm::FindQuery::new(pool)
            }

            /// Fetch all entities through a `Database` handle without exposing the raw pool type.
            pub async fn find_all(
                db: &::graphql_orm::db::Database<#backend_marker>,
            ) -> ::graphql_orm::Result<::std::vec::Vec<Self>> {
                ::graphql_orm::graphql::orm::EntityQuery::<Self, #backend_marker>::new()
                    .fetch_all(db)
                    .await
            }

            /// Fetch entities matching a typed where filter through a `Database` handle.
            pub async fn find_many(
                db: &::graphql_orm::db::Database<#backend_marker>,
                where_input: #where_input,
            ) -> ::graphql_orm::Result<::std::vec::Vec<Self>> {
                ::graphql_orm::graphql::orm::EntityQuery::<Self, #backend_marker>::new()
                    .filter_with_entity_matching(&where_input)
                    .fetch_all(db)
                    .await
            }

            #search_repository_method
            #keyset_repository_methods
            #search_rebuild_methods

            #read_repository_key_methods

            /// Update a single entity by primary key using the generated update input.
            #[allow(clippy::ptr_arg)]
            pub async fn update_by_id(
                db: &::graphql_orm::db::Database<#backend_marker>,
                id: &#pk_type_ty,
                input: #update_input,
            ) -> ::graphql_orm::Result<::std::option::Option<Self>> {
                ::graphql_orm::__private::repository_write::__update_by_id::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    id,
                    input,
                )
                .await
            }

            /// Update multiple entities matching a typed where filter.
            pub async fn update_where(
                db: &::graphql_orm::db::Database<#backend_marker>,
                where_input: #where_input,
                input: #update_input,
            ) -> ::graphql_orm::Result<i64> {
                ::graphql_orm::__private::repository_write::__update_where::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    where_input,
                    input,
                )
                .await
            }

            /// Delete a single entity by primary key.
            #[allow(clippy::ptr_arg)]
            pub async fn delete_by_id(
                db: &::graphql_orm::db::Database<#backend_marker>,
                id: &#pk_type_ty,
            ) -> ::graphql_orm::Result<bool> {
                ::graphql_orm::__private::repository_write::__delete_by_id::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    id,
                )
                .await
            }

            /// Delete multiple entities matching a typed where filter.
            pub async fn delete_where(
                db: &::graphql_orm::db::Database<#backend_marker>,
                where_input: #where_input,
            ) -> ::graphql_orm::Result<i64> {
                ::graphql_orm::__private::repository_write::__delete_where::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    where_input,
                )
                .await
            }

            /// Delete every row for this entity.
            ///
            /// This is intentionally separate from `delete_where`; empty
            /// `delete_where` filters continue to fail so accidental table-wide
            /// deletes remain visible in code review.
            pub async fn delete_all(
                db: &::graphql_orm::db::Database<#backend_marker>,
            ) -> ::graphql_orm::Result<i64> {
                ::graphql_orm::__private::repository_write::__delete_all::<Self, #backend_marker>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                )
                .await
            }

            /// Replace every row for this entity in one transaction.
            ///
            /// Existing rows are deleted, then the provided create inputs are
            /// inserted using the normal generated ORM write path. Mutation
            /// hooks, policies, search maintenance, and change events are
            /// preserved.
            pub async fn replace_all<I>(
                db: &::graphql_orm::db::Database<#backend_marker>,
                inputs: I,
            ) -> ::graphql_orm::Result<::std::vec::Vec<Self>>
            where
                I: ::std::iter::IntoIterator<Item = #create_input>,
            {
                ::graphql_orm::__private::repository_write::__replace_all::<Self, #backend_marker, I>(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    db,
                    inputs,
                )
                .await
            }

            /// Count entities matching the given filter
            pub fn count_query<'a>(pool: &'a #pool_type) -> ::graphql_orm::graphql::orm::EntityCountQuery<'a, Self, #where_input, #backend_marker> {
                ::graphql_orm::graphql::orm::EntityCountQuery::new(pool)
            }

            /// Count all entities through a `Database` handle without exposing the raw pool type.
            pub async fn count_all(
                db: &::graphql_orm::db::Database<#backend_marker>,
            ) -> ::graphql_orm::Result<i64> {
                ::graphql_orm::graphql::orm::EntityQuery::<Self, #backend_marker>::new()
                    .count(db)
                    .await
            }

            /// Count entities matching a typed where filter through a `Database` handle.
            pub async fn count(
                db: &::graphql_orm::db::Database<#backend_marker>,
                where_input: #where_input,
            ) -> ::graphql_orm::Result<i64> {
                ::graphql_orm::graphql::orm::EntityQuery::<Self, #backend_marker>::new()
                    .filter_with_entity_matching(&where_input)
                    .count(db)
                    .await
            }

            /// Search entities with fuzzy/similar text matching
            ///
            /// # Arguments
            /// * `pool` - Database connection pool
            /// * `field` - Name of the field to search (snake_case)
            /// * `query` - The search query text
            /// * `threshold` - Minimum similarity score (0.0-1.0, recommended: 0.5-0.7)
            /// * `filter` - Optional additional filter to apply
            /// * `limit` - Maximum number of results to return, at most
            ///   `graphql_orm::graphql::orm::SIMILAR_SEARCH_MAX_LIMIT` (1,000). The
            ///   helper scores up to five candidates per requested result. A
            ///   larger limit fails with `PAGE_LIMIT_EXCEEDED` and a negative one
            ///   with `INVALID_INPUT`; without a limit every matching row is scored.
            ///
            /// # Returns
            /// Vector of (entity, score) tuples, sorted by score descending
            ///
            /// # Example
            /// ```rust,ignore
            /// let matches = Entity::search_similar(
            ///     &pool,
            ///     "name",
            ///     "example",
            ///     0.6,
            ///     Some(EntityWhereInput {
            ///         name: Some(StringFilter::contains("ex")),
            ///         ..Default::default()
            ///     }),
            ///     Some(25),
            /// ).await?;
            ///
            /// for (entity, score) in matches {
            ///     println!("{}: {:.2}", entity.name, score);
            /// }
            /// ```
            pub async fn search_similar(
                pool: &#pool_type,
                field: &str,
                query: &str,
                threshold: f64,
                filter: ::std::option::Option<#where_input>,
                limit: ::std::option::Option<i64>,
            ) -> ::graphql_orm::Result<::std::vec::Vec<(Self, f64)>> {
                ::graphql_orm::__private::repository_write::__search_similar::<
                    Self,
                    #where_input,
                    #order_by_input,
                    #backend_marker,
                >(
                    ::graphql_orm::__private::GeneratedCallToken::__generated_code_only(),
                    pool,
                    field,
                    query,
                    threshold,
                    filter,
                    limit,
                    Self::get_searchable_field,
                )
                .await
            }

            /// Get a searchable field value by name (for fuzzy matching)
            #[doc(hidden)]
            fn get_searchable_field<'a>(entity: &'a Self, field: &str) -> ::std::option::Option<&'a str> {
                #searchable_field_match
            }
        }

        impl ::graphql_orm::__private::repository_write::GeneratedSingleKeyRepository for #struct_name {
            type RepoBackend = #backend_marker;
            type Id = #pk_type_ty;
            type CreateInput = #create_input;
            type UpdateInput = #update_input;
            type WhereInput = #where_input;

            const __GOM_INSERT_SQL: &'static str = #insert_sql;
            const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str] = &[#(#create_mutation_field_literals),*];
            const __GOM_MANAGED_VERSION_COLUMN: ::std::option::Option<&'static str> = #managed_version_column_option;
            const __GOM_HAS_NOTIFY_HANDLER: bool = #has_notify_handler;
            const __GOM_CREATE_FIELDS: &'static [::graphql_orm::graphql::orm::GeneratedCreateField<#create_input>] = Self::__GOM_CREATE_FIELDS;
            const __GOM_UPDATE_FIELDS: &'static [::graphql_orm::graphql::orm::GeneratedUpdateField<#update_input>] = Self::__GOM_UPDATE_FIELDS;

            fn __gom_pk_ref(&self) -> &Self::Id {
                &self.#pk_field
            }

            fn __gom_bind_id(id: &Self::Id) -> ::graphql_orm::graphql::orm::SqlValue {
                #pk_bind_value_ref
            }

            fn __gom_id_string(id: &Self::Id) -> ::std::string::String {
                #pk_id_for_ref
            }

            fn __gom_capture_state(&self) -> ::graphql_orm::Result<::graphql_orm::graphql::orm::EntityState> {
                Self::__gom_capture_entity_state(self)
            }

            #[allow(unused_imports, unused_variables)]
            fn __gom_prepare_insert(
                input: &Self::CreateInput,
            ) -> ::graphql_orm::Result<(Self::Id, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>)> {
                use ::graphql_orm::graphql::orm::{DatabaseEntity, SqlValue};
                #created_pk_init
                let mut bind_values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                #prepend_pk_bind
                #(#insert_binds_repo)*
                ::std::result::Result::Ok((created_pk, bind_values))
            }

            #[allow(unused_variables)]
            fn __gom_validate_create_input(input: &Self::CreateInput) -> ::graphql_orm::Result<()> {
                #(#repository_create_temporal_checks)*
                ::std::result::Result::Ok(())
            }

            #[allow(unused_variables)]
            fn __gom_validate_update_input(input: &Self::UpdateInput) -> ::graphql_orm::Result<()> {
                #(#update_input_checks)*
                ::std::result::Result::Ok(())
            }

            #[allow(unused_variables)]
            fn __gom_client_supplied_update_fields(
                input: &Self::UpdateInput,
            ) -> ::std::collections::HashSet<&'static str> {
                #update_client_supplied
                __gom_client_supplied
            }

            #[allow(unused_variables)]
            fn __gom_reset_principal_key_update(input: &mut Self::UpdateInput) {
                #principal_key_update_reset
            }

            #[allow(unused_mut, unused_variables)]
            fn __gom_build_update_assignments(
                input: &Self::UpdateInput,
            ) -> ::graphql_orm::Result<(
                ::std::vec::Vec<::std::string::String>,
                ::std::vec::Vec<&'static str>,
                ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>,
            )> {
                let mut set_clauses: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
                let mut changed_fields: ::std::vec::Vec<&'static str> = ::std::vec::Vec::new();
                let mut values: ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue> = ::std::vec::Vec::new();
                #update_assignments_repo_call
                #repository_updated_at
                #repository_version_assignment
                ::std::result::Result::Ok((set_clauses, changed_fields, values))
            }

            fn __gom_require_version_headroom(&self) -> ::graphql_orm::Result<()> {
                Self::__gom_require_managed_version_headroom(self)
            }

            fn __gom_validate_scalar_write_filter(filter: &Self::WhereInput) -> ::graphql_orm::Result<()> {
                filter.__gom_require_scalar_write_filter().map_err(::graphql_orm::graphql::errors::sqlx_error_from_public)
            }

            fn __gom_queue_change<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                action: ::graphql_orm::graphql::orm::ChangeAction,
                entity: &'a Self,
            ) -> impl ::std::future::Future<Output = ::graphql_orm::Result<()>> + ::std::marker::Send + 'a {
                Self::__gom_queue_changed_event(hook_ctx, action, ::std::option::Option::Some(entity))
            }
        }

        impl ::graphql_orm::graphql::orm::MutationContextInsert<#backend_marker> for #struct_name {
            type CreateInput = #create_input;

            fn insert_in_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                input: Self::CreateInput,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<Self>> {
                ::std::boxed::Box::pin(async move { Self::__gom_insert_with_mutation_context(hook_ctx, input).await })
            }
        }

        #upsert_trait_impl
        #single_bounded_trait_impls
        #set_delete_model_impl
        #retention_surface
        #cas_trait_impl
        #keyset_trait_impl

        impl #struct_name {
            #managed_version_helper_methods
        }

        impl ::graphql_orm::graphql::orm::MutationContextUpdateById<#backend_marker> for #struct_name {
            type Id = #pk_type_ty;
            type UpdateInput = #update_input;

            fn update_by_id_in_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &'a Self::Id,
                input: Self::UpdateInput,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::std::option::Option<Self>>> {
                ::std::boxed::Box::pin(async move { Self::__gom_update_by_id_with_mutation_context(hook_ctx, id, input).await })
            }
        }

        impl ::graphql_orm::graphql::orm::MutationContextUpdateWhere<#backend_marker> for #struct_name {
            type WhereInput = #where_input;
            type UpdateInput = #update_input;

            fn update_where_in_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                where_input: Self::WhereInput,
                input: Self::UpdateInput,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<i64>> {
                ::std::boxed::Box::pin(async move { Self::__gom_update_where_with_mutation_context(hook_ctx, where_input, input).await })
            }
        }

        impl ::graphql_orm::graphql::orm::MutationContextDeleteById<#backend_marker> for #struct_name {
            type Id = #pk_type_ty;

            fn delete_by_id_in_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &'a Self::Id,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<bool>> {
                ::std::boxed::Box::pin(async move { Self::__gom_delete_by_id_with_mutation_context(hook_ctx, id).await })
            }
        }

        impl ::graphql_orm::graphql::orm::MutationContextDeleteWhere<#backend_marker> for #struct_name {
            type WhereInput = #where_input;

            fn delete_where_in_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                where_input: Self::WhereInput,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<i64>> {
                ::std::boxed::Box::pin(async move { Self::__gom_delete_where_with_mutation_context(hook_ctx, where_input).await })
            }
        }

        impl ::graphql_orm::graphql::orm::MutationContextFindById<#backend_marker> for #struct_name {
            type Id = #pk_type_ty;

            fn find_by_id_in_mutation_context<'a>(
                hook_ctx: &'a mut ::graphql_orm::graphql::orm::MutationContext<'_, #backend_marker>,
                id: &'a Self::Id,
            ) -> ::graphql_orm::futures::future::BoxFuture<'a, ::graphql_orm::Result<::std::option::Option<Self>>> {
                ::std::boxed::Box::pin(async move { Self::__gom_fetch_by_id_on(hook_ctx, id).await })
            }
        }

        #dependent_deletes_impl
    }
}
