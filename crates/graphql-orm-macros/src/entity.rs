mod codegen;
mod codegen_emit;
mod codegen_fields;
mod codegen_relations;
mod codegen_traits;
mod entity_attrs;
mod enum_text;
mod field_attrs;
mod filters;
mod helpers;
mod metadata;
mod policy_rls;
mod projections;
mod row_decode;
mod sql_types;
mod visibility;

#[cfg(test)]
mod tests;

pub(crate) use codegen::{
    federation_key_witness_tokens, generate_complex_identity_fields, generate_graphql_entity,
    generate_graphql_schema_entity,
};
pub(crate) use entity_attrs::{
    has_graphql_entity_attribute, has_repository_entity_attribute, parse_entity_metadata,
    validate_backend_search_declarations,
};
pub(crate) use enum_text::insert_expr as enum_text_insert_expr;
pub(crate) use field_attrs::{
    collect_parsed_fields, graphql_write_input_type, parse_field_metadata,
    validate_host_timestamp_fields,
};
pub(crate) use helpers::{
    current_updated_at_expr, humanize_identifier, order_field_variant,
    relation_change_propagation_tokens, relation_delete_policy_tokens, relation_target_ident,
    rust_ident_from_graphql_name, semantic_classification_rank, semantic_classification_tokens,
    semantic_doc_description, spatial_geometry_type_tokens, validate_semantic_classification,
    validate_semantic_description,
};
pub(crate) use metadata::{
    EntityMetadata, FieldMetadata, ParsedField, RelationConditionMetadata, RelationConditionValue,
    UpdateAssuranceMetadata,
};
pub(crate) use policy_rls::{
    resolver_auth_mode_tokens, resolver_auth_mode_value_tokens, schema_policy_tokens,
    validate_resolver_auth_mode, validate_schema_policy,
};
pub(crate) use projections::build_derived_column_infos;
pub(crate) use sql_types::{
    chrono_temporal_type, decimal_definition_tokens, is_bool_type, is_byte_vec_type,
    is_mssql_temporal_type, is_option_type, is_serde_json_value_or_option, is_string_type,
    is_uuid_type, is_vec_type, option_inner_type, scalar_text_bind_tokens, type_path_last_ident,
};
pub(crate) use visibility::{
    RelationKeyDisclosure, graphql_relation_target_checks, has_graphql_complex,
    has_graphql_object_skip, relation_certified_columns, relation_column_identity,
    relation_generated_output_is_statically_readable, relation_key_disclosure_mask,
    relation_key_visibility_tokens, skip_foreign_option, validate_graphql_relation_keys,
};
