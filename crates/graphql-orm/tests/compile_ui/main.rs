//! Compile-fail and compile-pass contracts (trybuild), in one test binary.
//!
//! Each module was a separate integration-test binary before #508; they share
//! `support/ui.rs` and its OS lock, so they ran one at a time anyway. Filter a
//! module with `cargo test -p graphql-orm --test compile_ui <module>::`.
#[path = "../support/ui.rs"]
mod ui;

mod append_only_ui;
mod backend_selected_entity_ui;
mod backend_selection_ui;
mod companion_changed_ui;
mod composite_relations_ui;
mod composite_write_unavailable_ui;
mod conditional_index_ui;
mod conditional_propagation_ui;
mod contract_removals_ui;
mod create_acknowledge_ui;
mod default_sort_ui;
mod dependent_delete_ui;
mod derived_scalar_ui;
mod empty_order_ui;
mod enum_text_ui;
mod federation_entity_keys_ui;
mod final386_ui;
mod generated_mutation_exposure_postgres_ui;
mod generated_mutation_exposure_ui;
mod generated_root_opt_out_ui;
mod hidden_source_keys_ui;
mod host_timestamp_ui;
mod internal_keys_ui;
mod legacy_noop_attributes_ui;
mod mssql_identity_pk_ui;
mod mssql_search_ui;
mod mssql_temporal_column_ui;
mod mssql_write_unavailable_ui;
mod mutation_shapes_ui;
mod nested_create_ui;
mod object_fields_ui;
mod operation_authorization_ui;
mod order_aggregate_ui;
mod ordinary_index_ui;
mod policy_decision_ui;
mod principal_upserts_ui;
mod private_repository_predicates_ui;
mod propagate_change_action_ui;
mod query_hygiene_ui;
mod read_projection_ui;
mod recheck386_ui;
mod record_version_ui;
mod relation_delete_policy_ui;
mod relations_complex_ui;
mod repository_only_entity_ui;
mod retention_boundary_ui;
mod review386_ui;
mod rls_ui;
mod root_field_collisions_ui;
mod schema_only_entity_ui;
mod schema_roots_ergonomics_ui;
mod search_json_ui;
mod search_relation_ui;
mod semantic_catalogue_ui;
mod server_only_keys_ui;
mod simple_object_hidden_ui;
mod skip_false_compat_ui;
mod sort_normalizer_ui;
mod spatial_field_ui;
mod stable_type_id_ui;
mod transform_write_ui;
mod transient_input_delete_version_ui;
mod update_assurance_ui;
mod upsert_validation_ui;
mod write_pipeline_ui;
mod zero_public_write_inputs_ui;

#[cfg(feature = "sqlite")]
fn compile_fail_with_rust_199_snapshot(cases: &ui::UiTests, path: &str) {
    static USE_NEW_SNAPSHOTS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let use_new_snapshot = *USE_NEW_SNAPSHOTS.get_or_init(|| {
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let output = std::process::Command::new(rustc)
            .arg("--version")
            .output()
            .expect("get compiler version for UI snapshots");
        assert!(output.status.success(), "rustc --version failed");
        String::from_utf8_lossy(&output.stdout).starts_with("rustc 1.99.")
    });
    if use_new_snapshot {
        let fixture = path.strip_suffix(".rs").expect("UI fixture is a Rust file");
        cases.compile_fail(format!("{fixture}_rust_199.rs"));
    } else {
        cases.compile_fail(path);
    }
}
