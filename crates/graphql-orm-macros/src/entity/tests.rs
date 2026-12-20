use super::codegen::generate_entity_impl;
use super::codegen::generate_graphql_entity;
#[cfg(feature = "mssql")]
use super::codegen::generate_graphql_schema_entity;
use super::entity_attrs::{
    bounded_generated_identifier, parse_entity_metadata, rewrite_named_order_parameters,
    validate_graphql_order_name, validate_order_expression,
};
use super::field_attrs::{
    parse_field_metadata, validate_host_timestamp, validate_host_timestamp_fields,
};
use super::helpers::{primary_key_default_sort, render_default_sort};
use super::sql_types::rust_type_to_sql_type;
use super::visibility::{has_graphql_complex, scalar_output_is_readable};
use crate::backend::{BackendKind, backend_quote_identifier_path};
#[cfg(feature = "sqlite")]
use quote::quote;
use syn::{DeriveInput, Field};

#[cfg(test)]
mod order_expression_tests {
    use super::{
        DeriveInput, generate_graphql_entity, rewrite_named_order_parameters,
        validate_graphql_order_name, validate_order_expression,
    };

    #[test]
    fn unbound_orders_emit_one_sql_renderer() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            let mut input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(table = "items", plural = "Items", backend = "{backend}")]
                #[graphql_orm(order_expression(name = "Rank", expression = "score + 1"))]
                struct Item {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    #[sortable]
                    score: i32,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_entity(&input).unwrap().to_string();
            assert!(generated.contains("fn to_sql_order"));
            assert!(generated.contains("fn referenced_fields"));
            assert!(
                !generated.contains("fn to_sort_expression"),
                "unbound sorts should inherit all three DatabaseOrderBy renderers on {backend}"
            );

            // No derived scalar or relation count can mask a missing provider guard.
            input.attrs.push(syn::parse_quote! {
                #[graphql_orm(order_expression(
                    name = "Distance",
                    expression = "score - :target",
                    parameters = "rank_parameters"
                ))]
            });
            let bound = generate_graphql_entity(&input).unwrap().to_string();
            assert_eq!(
                bound.matches("fn to_sort_expression").count(),
                3,
                "{backend}"
            );
            assert!(bound.contains("rank_parameters (ctx)"), "{backend}");
        }
    }

    #[test]
    fn accepts_one_server_defined_expression() {
        validate_graphql_order_name("Duration", proc_macro2::Span::call_site()).unwrap();
        validate_order_expression(
            "COALESCE(finished_at, started_at) - started_at",
            proc_macro2::Span::call_site(),
        )
        .unwrap();
    }

    #[test]
    fn rejects_reserved_names_and_multi_statement_sql() {
        assert!(validate_graphql_order_name("__duration", proc_macro2::Span::call_site()).is_err());
        assert!(
            validate_order_expression(
                "finished_at; DROP TABLE jobs",
                proc_macro2::Span::call_site()
            )
            .is_err()
        );
        assert!(
            validate_order_expression(
                "finished_at /* request-controlled */",
                proc_macro2::Span::call_site()
            )
            .is_err()
        );
    }

    #[test]
    fn rewrites_only_named_server_parameters() {
        let (sql, names) = rewrite_named_order_parameters(
            "COALESCE(exit_time, :as_of) - entry_time + :offset",
            proc_macro2::Span::call_site(),
        )
        .unwrap();
        assert_eq!(sql, "COALESCE(exit_time, ?) - entry_time + ?");
        assert_eq!(names, ["as_of", "offset"]);

        let (sql, names) = rewrite_named_order_parameters(
            "payload::text || ':literal'",
            proc_macro2::Span::call_site(),
        )
        .unwrap();
        assert_eq!(sql, "payload::text || ':literal'");
        assert!(names.is_empty());
        assert!(
            rewrite_named_order_parameters("exit_time - ?", proc_macro2::Span::call_site())
                .is_err()
        );
    }
}

#[cfg(test)]
mod host_timestamp_tests {
    use super::*;
    use syn::parse_quote;

    #[test]
    fn offset_datetime_column_mapping_requires_field_opt_in() {
        let legacy: Field = parse_quote!(expiry: Option<time::OffsetDateTime>);
        let explicit: Field = parse_quote!(
            #[graphql_orm(time_offset_datetime)]
            expiry: Option<time::OffsetDateTime>
        );
        let legacy_meta = parse_field_metadata(&legacy).unwrap();
        assert_eq!(
            rust_type_to_sql_type(BackendKind::Postgres, &legacy.ty, &legacy_meta),
            "TEXT"
        );
        assert_eq!(
            rust_type_to_sql_type(BackendKind::Mssql, &legacy.ty, &legacy_meta),
            "NVARCHAR(MAX)"
        );
        let explicit_meta = parse_field_metadata(&explicit);
        if cfg!(feature = "time") {
            let explicit_meta = explicit_meta.unwrap();
            for (backend, sql_type) in [
                (BackendKind::Sqlite, "TEXT"),
                (BackendKind::Postgres, "TIMESTAMPTZ"),
                (BackendKind::Mssql, "DATETIMEOFFSET"),
            ] {
                assert_eq!(
                    rust_type_to_sql_type(backend, &explicit.ty, &explicit_meta),
                    sql_type
                );
            }
        } else {
            assert!(
                explicit_meta
                    .err()
                    .expect("missing feature diagnostic")
                    .to_string()
                    .contains("time feature")
            );
        }
    }

    #[test]
    fn classification_preserves_distinct_legacy_name_rules() {
        let rust_timestamp: Field = parse_quote!(created_at: i64);
        let physical_timestamp: Field =
            parse_quote!(#[graphql_orm(db_column = "updated_at")] modified: i64);
        let meta = parse_field_metadata(&rust_timestamp).unwrap();
        assert!(meta.timestamp_behavior("created_at").exclude_input);
        assert!(!meta.timestamp_behavior("created_at").update_updated_at);
        let meta = parse_field_metadata(&physical_timestamp).unwrap();
        assert!(!meta.timestamp_behavior("modified").exclude_input);
        assert!(meta.timestamp_behavior("modified").update_updated_at);
        let host: Field = parse_quote!(#[graphql_orm(timestamp = "host", db_column = "updated_at")] created_at: i64);
        let meta = parse_field_metadata(&host).unwrap();
        assert!(!meta.timestamp_behavior("created_at").exclude_input);
        assert!(!meta.timestamp_behavior("created_at").update_updated_at);
    }

    #[test]
    fn unsupported_modes_and_duplicate_annotations_fail() {
        for field in [
            parse_quote!(#[graphql_orm(timestamp = "automatic")] created_at: i64),
            parse_quote!(#[graphql_orm(timestamp = "host", timestamp = "host")] created_at: i64),
            parse_quote!(#[graphql_orm(timestamp = "host")] #[graphql_orm(timestamp = "host")] created_at: i64),
        ] {
            assert!(parse_field_metadata(&field).is_err());
        }
    }

    #[test]
    fn invalid_declarations_fail_before_emission() {
        let invalid: Vec<Field> = vec![
            parse_quote!(#[graphql_orm(timestamp = "host")] unrelated: i64),
            parse_quote!(#[graphql_orm(timestamp = "host")] created_at: bool),
            parse_quote!(#[graphql_orm(timestamp = "host")] created_at: Option<Option<i64>>),
            parse_quote!(#[graphql_orm(timestamp = "host")] #[date_field] created_at: i64),
            parse_quote!(#[graphql_orm(timestamp = "host")] #[skip_db] created_at: i64),
            parse_quote!(#[graphql_orm(timestamp = "host")] #[primary_key] created_at: i64),
            parse_quote!(#[graphql_orm(timestamp = "host", version)] updated_at: i64),
            parse_quote!(#[graphql_orm(timestamp = "host", auto_generated = true)] created_at: i64),
            parse_quote!(#[graphql_orm(timestamp = "host")] #[relation(target = "Other", from = "id", to = "id")] created_at: Option<i64>),
        ];
        for field in invalid {
            assert!(validate_host_timestamp(&field, true, false).is_err());
        }
        let valid: Field = parse_quote!(#[graphql_orm(timestamp = "host", db_column = "updated_at", default = false, auto_generated = false)] modified: Option<i64>);
        assert!(validate_host_timestamp(&valid, true, false).is_ok());
        let text: Field = parse_quote!(#[graphql_orm(timestamp = "host", db_column = "updated_at")] observed: Option<String>);
        assert!(validate_host_timestamp(&text, true, false).is_ok());
        assert!(validate_host_timestamp(&valid, false, false).is_err());
        let restricted: Field =
            parse_quote!(#[graphql_orm(timestamp = "host", write = false)] created_at: i64);
        assert!(validate_host_timestamp(&restricted, true, false).is_ok());
        let inferred: Field = parse_quote!(#[graphql_orm(timestamp = "host", db_column = "updated_at", auto_generated = false)] id: i64);
        assert!(validate_host_timestamp(&inferred, true, true).is_err());
        assert!(validate_host_timestamp(&inferred, true, false).is_ok());
        let fields = syn::punctuated::Punctuated::from_iter([inferred.clone()]);
        assert!(validate_host_timestamp_fields(&fields, true).is_err());
        let explicit: Field = parse_quote!(#[primary_key] key: String);
        let fields = syn::punctuated::Punctuated::from_iter([explicit, inferred]);
        assert!(validate_host_timestamp_fields(&fields, true).is_ok());
    }
}

#[cfg(test)]
mod mssql_money_attribute_tests {
    use super::*;
    use syn::parse_quote;

    #[test]
    fn rejects_wrong_backend_and_conflicting_decimal_metadata() {
        // Any enabled backend other than SQL Server is the wrong one; with
        // only `mssql` enabled there is none to name.
        let wrong =
            crate::backend::enabled_backends()
                .into_iter()
                .find_map(|backend| match backend {
                    BackendKind::Sqlite => Some("sqlite"),
                    BackendKind::Postgres => Some("postgres"),
                    BackendKind::Mssql => None,
                });
        if let Some(wrong) = wrong {
            let wrong_backend: DeriveInput = parse_quote! {
                #[graphql_entity(backend = #wrong, table = "amounts", plural = "Amounts")]
                struct Amount { #[primary_key] id: i64, #[graphql_orm(mssql_money)] value: rust_decimal::Decimal }
            };
            assert!(
                generate_graphql_entity(&wrong_backend)
                    .unwrap_err()
                    .to_string()
                    .contains("mssql_money requires backend")
            );
        }
        let conflicting: Field = parse_quote! {
            #[graphql_orm(mssql_money, decimal(precision = 18, scale = 4))]
            value: rust_decimal::Decimal
        };
        assert!(
            parse_field_metadata(&conflicting)
                .err()
                .unwrap()
                .to_string()
                .contains("cannot be combined")
        );
        let valid: Field = parse_quote! {
            #[graphql_orm(mssql_money)] value: Option<rust_decimal::Decimal>
        };
        let parsed = parse_field_metadata(&valid).unwrap();
        assert_eq!(parsed.decimal, Some((19, 4)));
        assert!(parsed.mssql_money);
        let wrong_type: Field = parse_quote! {
            #[graphql_orm(mssql_money)] value: String
        };
        assert!(
            parse_field_metadata(&wrong_type)
                .err()
                .unwrap()
                .to_string()
                .contains("requires rust_decimal::Decimal")
        );
    }
}

#[cfg(test)]
mod generated_identifier_tests {
    use super::bounded_generated_identifier;

    #[test]
    fn names_within_the_limit_are_unchanged() {
        let exact = format!("idx_{}", "a".repeat(59));
        assert_eq!(exact.len(), 63);
        assert_eq!(bounded_generated_identifier(exact.clone()), exact);
        assert_eq!(
            bounded_generated_identifier("idx_users_email".to_owned()),
            "idx_users_email"
        );
    }

    #[test]
    fn long_names_are_deterministically_bounded() {
        let full = "idx_graphql_orm_ai_provider_webhook_receipts_provider_kind_provider_profile_id_provider_response_id_state".to_owned();
        let bounded = bounded_generated_identifier(full.clone());
        assert_eq!(bounded.len(), 63);
        assert!(bounded.starts_with("idx_graphql_orm_ai_provider_webhook_receipts_p_"));
        assert_eq!(bounded, bounded_generated_identifier(full.clone()));
        let other = bounded_generated_identifier(format!("{full}_x"));
        assert_ne!(bounded, other);
        assert_eq!(&bounded[..46], &other[..46]);
    }

    #[test]
    fn bounding_respects_character_boundaries() {
        let full = format!("idx_{}é{}", "a".repeat(41), "b".repeat(40));
        let bounded = bounded_generated_identifier(full);
        assert!(bounded.len() <= 63);
        assert!(bounded.is_char_boundary(bounded.len() - 17));
    }
}

#[cfg(test)]
mod object_visibility_tests {
    use super::*;
    use syn::parse::Parser;

    #[test]
    fn hidden_source_pair_checks_every_backend() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            let policy = if backend == "mssql" {
                r#", schema_policy = "external_writable""#
            } else {
                ""
            };
            let input: syn::DeriveInput = syn::parse_str(&format!(r#"
                #[graphql_entity(backend = "{backend}", table = "entries", plural = "Entries"{policy})]
                struct Entry {{
                    #[primary_key] #[sortable] id: i32,
                    target_id: i32,
                    #[graphql(skip)] #[graphql_orm(read = false, subscribe = false)]
                    partition: String,
                    #[graphql(skip)] #[graphql_orm(read = false)]
                    #[relation(target = "Parent", from = ["target_id", "partition"], to = ["id", "tenant"],
                               propagate_change = "up", emit_fk = false,
                               hidden_source_key(from = "partition", to = "tenant"))]
                    parent: Option<Parent>,
                }}
            "#)).unwrap();
            let tokens = generate_entity_impl(&input, false, false)
                .unwrap()
                .to_string();
            assert!(tokens.contains("RelationKeyVisibility :: Internal"));
            assert!(tokens.contains("PROPAGATION_COLUMNS"));
            assert!(tokens.contains("generated_propagation_column"));
        }
    }

    #[test]
    fn unreadable_relation_keys_and_changed_keys_are_rejected_on_every_backend() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            for attribute in [
                "#[graphql_orm(private)]",
                "#[graphql_orm(read = false)]",
                "#[graphql(skip)]",
                "#[graphql(skip_output)]",
                "#[input_only]",
            ] {
                let input: DeriveInput = syn::parse_str(&format!(r#"
                    #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                    struct Record {{
                        #[primary_key] id: String,
                        {attribute} hidden_key: String,
                        #[relation(target = "Record", from = "hidden_key", to = "id", emit_fk = false)]
                        related: Vec<Record>,
                    }}
                "#)).unwrap();
                let error = generate_entity_impl(&input, false, false).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("unreadable local key `hidden_key`")
                );
                // Hiding the relation is a supported repair on every backend.
                let mut repaired = input.clone();
                let syn::Data::Struct(data) = &mut repaired.data else {
                    unreachable!()
                };
                data.fields
                    .iter_mut()
                    .next_back()
                    .unwrap()
                    .attrs
                    .push(syn::parse_quote!(#[graphql_orm(read = false)]));
                generate_entity_impl(&repaired, false, false).unwrap();

                let input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                    struct Record {{
                        #[primary_key] {attribute} id: String,
                        label: String,
                    }}
                "#
                ))
                .unwrap();
                let error = crate::operations::generate_graphql_operations(&input).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("generated Changed events disclose primary keys")
                );
            }
        }
    }

    #[test]
    fn condition_columns_require_readability_on_every_backend() {
        for backend in crate::backend::enabled_backends() {
            for attribute in [
                "#[graphql_orm(private)]",
                "#[graphql_orm(read = false)]",
                "#[input_only]",
            ] {
                for (condition, message) in [
                    (
                        "source_condition(field = \"tier\", equals = 7)",
                        "unreadable source condition column `tier`",
                    ),
                    (
                        "target_condition(column = \"tier_code\", equals = 7)",
                        "unreadable self-target condition column `tier_code`",
                    ),
                ] {
                    let input: DeriveInput = syn::parse_str(&format!(r#"
                        #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                        struct Record {{
                            #[primary_key] id: i32,
                            {attribute} #[graphql_orm(db_column = "tier_code")] tier: i32,
                            #[relation(target = "Record", from = "id", to = "id", {condition}, multiple, emit_fk = false)]
                            related: Vec<Record>,
                        }}
                    "#, backend = backend.name())).unwrap();
                    assert!(
                        generate_entity_impl(&input, false, false)
                            .unwrap_err()
                            .to_string()
                            .contains(message)
                    );
                    let mut hidden = input.clone();
                    let syn::Data::Struct(data) = &mut hidden.data else {
                        unreachable!()
                    };
                    data.fields
                        .iter_mut()
                        .next_back()
                        .unwrap()
                        .attrs
                        .push(syn::parse_quote!(#[graphql_orm(read = false)]));
                    generate_entity_impl(&hidden, false, false).unwrap();
                }
            }
        }
    }

    #[test]
    fn self_relation_keys_resolve_physical_names_and_sql_quoting() {
        for backend in crate::backend::enabled_backends() {
            for target in ["SecretKey", "secretkey", "\"SecretKey\""] {
                let public_column = if backend == BackendKind::Postgres && target == "secretkey" {
                    "#[graphql_orm(db_column = \"secretkey\")] public_key: String,"
                } else {
                    ""
                };
                let input: DeriveInput = syn::parse_str(&format!(r##"
                    #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                    struct Record {{
                        #[primary_key] id: String,
                        #[graphql_orm(private, db_column = "SecretKey")]
                        hidden_key: String,
                        {public_column}
                        #[relation(target = "Record", from = "id", to = {target:?}, emit_fk = false)]
                        related: Vec<Record>,
                    }}
                "##, backend=backend.name())).unwrap();
                let result = generate_entity_impl(&input, false, false);
                if backend == BackendKind::Postgres && target == "secretkey" {
                    result.unwrap();
                } else {
                    assert!(result.unwrap_err().to_string().contains("self-target key"));
                }
            }
        }
    }

    #[test]
    fn internal_keys_enforce_asymmetric_disclosure_on_every_backend() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            // Asymmetric source-internal -> public target (including single-key).
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                struct Record {{
                    #[primary_key] id: String,
                    public_binding: String,
                    #[graphql_orm(private)]
                    private_binding: String,
                    #[relation(
                        target = "Record",
                        from = "private_binding",
                        to = "public_binding",
                        internal_key(from = "private_binding", to = "public_binding", side = "source"),
                        emit_fk = false
                    )]
                    by_private_source: Option<Box<Record>>,
                    #[relation(
                        target = "Record",
                        from = ["id", "public_binding"],
                        to = ["id", "private_binding"],
                        internal_key(from = "public_binding", to = "private_binding", side = "target"),
                        emit_fk = false
                    )]
                    by_private_target: Option<Box<Record>>,
                    #[relation(
                        target = "Record",
                        from = ["id", "private_binding"],
                        to = ["id", "private_binding"],
                        internal_key(from = "private_binding", to = "private_binding", side = "both"),
                        emit_fk = false
                    )]
                    by_both_private: Option<Box<Record>>,
                }}
            "#
            ))
            .unwrap();
            let tokens = generate_entity_impl(&input, false, false)
                .unwrap()
                .to_string();
            assert!(tokens.contains("INTERNAL_UNREADABLE_COLUMNS"));
            assert!(tokens.contains("INTERNAL_JOIN_COLUMNS"));

            // Readable source with side = "source" is refused.
            let bad_source: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                struct Record {{
                    #[primary_key] id: String,
                    public_binding: String,
                    #[relation(
                        target = "Record",
                        from = "public_binding",
                        to = "public_binding",
                        internal_key(from = "public_binding", to = "public_binding", side = "source"),
                        emit_fk = false
                    )]
                    bad: Option<Box<Record>>,
                }}
            "#
            ))
            .unwrap();
            assert!(
                generate_entity_impl(&bad_source, false, false)
                    .unwrap_err()
                    .to_string()
                    .contains(
                        "internal_key source `public_binding` must stay off public projections"
                    )
            );

            // Readable self-target with side = "target" is refused.
            let bad_target: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                struct Record {{
                    #[primary_key] id: String,
                    public_binding: String,
                    #[relation(
                        target = "Record",
                        from = "public_binding",
                        to = "public_binding",
                        internal_key(from = "public_binding", to = "public_binding", side = "target"),
                        emit_fk = false
                    )]
                    bad: Option<Box<Record>>,
                }}
            "#
            ))
            .unwrap();
            assert!(
                generate_entity_impl(&bad_target, false, false)
                    .unwrap_err()
                    .to_string()
                    .contains(
                        "internal_key target `public_binding` must stay off public projections"
                    )
            );
        }
    }

    #[test]
    fn relation_output_metadata_distinguishes_owned_implementation_skips() {
        for backend in crate::backend::enabled_backends() {
            for (attribute, delegated) in [
                ("", true),
                ("#[graphql(skip)]", false),
                ("#[graphql(skip = true)]", false),
                ("#[graphql(skip = false)]", true),
                ("#[graphql(skip_output)]", false),
                ("#[graphql(skip_output = false)]", true),
                ("#[graphql(visible = false)]", false),
                ("#[graphql(guard = \"Guard\")]", false),
                ("#[graphql_orm(private)]", false),
                ("#[graphql_orm(read = false)]", false),
                ("#[input_only]", false),
                ("#[graphql_orm(read_policy = \"owner\")]", false),
            ] {
                for metadata_only in [false, true] {
                    let input: DeriveInput = syn::parse_str(&format!(r#"
                        #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                        struct Record {{
                            #[primary_key] id: i64,
                            {attribute}
                            #[relation(target = "Record", from = "id", to = "id", emit_fk = false)]
                            related: Option<Box<Record>>,
                        }}
                    "#, backend = backend.name())).unwrap();
                    let result = generate_entity_impl(&input, metadata_only, false);
                    if !metadata_only
                        && (attribute.contains("visible") || attribute.contains("guard"))
                    {
                        assert!(result.unwrap_err().to_string().contains("ORM-owned"));
                        continue;
                    }
                    let tokens = result.unwrap().to_string();
                    let relation = tokens.split("RelationMetadata {").nth(1).unwrap();
                    let expected = metadata_only && delegated;
                    assert!(
                        relation
                            .split("is_readable : ")
                            .nth(1)
                            .unwrap()
                            .starts_with(&format!("{expected} ||")),
                        "{attribute}, metadata_only={metadata_only}: {relation}"
                    );
                }
            }
        }
    }

    #[test]
    fn only_delegated_objects_support_graphql_output_restrictions() {
        for (attribute, delegated_readable) in [
            ("#[graphql(flatten)]", false),
            ("#[graphql(flatten = false)]", true),
            ("#[graphql(visible = false)]", false),
            ("#[graphql(visible = true)]", true),
            ("#[graphql(visible = \"visible_to_reader\")]", false),
            ("#[graphql(guard = \"Guard\")]", false),
            ("#[graphql(inaccessible)]", false),
            ("#[graphql(inaccessible = false)]", true),
        ] {
            let field = syn::Field::parse_named
                .parse_str(&format!("{attribute} value: String"))
                .unwrap();
            let metadata = parse_field_metadata(&field).unwrap();
            assert_eq!(
                scalar_output_is_readable(&field, &metadata, false, &[]),
                delegated_readable,
                "{attribute}"
            );
            for backend in crate::backend::enabled_backends() {
                let mut input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    #[graphql_entity(backend = "{}", table = "records", plural = "Records")]
                    struct Record {{
                        #[primary_key] id: i64,
                        {attribute} value: String,
                    }}
                    "#,
                    backend.name()
                ))
                .unwrap();
                let err = generate_graphql_entity(&input).expect_err(attribute);
                assert!(err.to_string().contains("ORM-owned"), "{err}");
                input.attrs.push(syn::parse_quote!(#[graphql(complex)]));
                generate_graphql_entity(&input).unwrap();
            }
        }
    }

    #[test]
    fn owned_graphql_options_are_specific_to_structs_and_fields() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            for object_fields in [None, Some(quote::quote!(#[graphql_orm(object_fields)]))] {
                let valid: DeriveInput = syn::parse_quote! {
                    #[graphql_entity(backend = #backend, table = "records", plural = "Records")]
                    #object_fields
                    #[graphql(rename_fields = "snake_case")]
                    struct Record {
                        #[primary_key] id: i64,
                        #[graphql(name = "label", skip_output = false)] value: String,
                        #[graphql(skip)] hidden: String,
                        #[graphql(skip_output)] write_only: String,
                    }
                };
                generate_graphql_entity(&valid).unwrap();

                let invalid: DeriveInput = syn::parse_quote! {
                    #[graphql_entity(backend = #backend, table = "records", plural = "Records")]
                    #object_fields
                    #[graphql(name = "Alias", skip, skip_output)]
                    #[graphql(complex = true, r#guard = "Guard", future_object(flag))]
                    struct Record {
                        #[primary_key] id: i64,
                        #[graphql(skip_output, rename_fields = "camelCase", r#future_field)]
                        #[graphql(directive = scopes::apply(vec!["read"]))]
                        write_only: String,
                    }
                };
                let errors = generate_graphql_entity(&invalid).unwrap_err();
                let messages: Vec<_> = errors.into_iter().map(|e| e.to_string()).collect();
                let expected = [
                    "name",
                    "skip",
                    "skip_output",
                    "complex",
                    "guard",
                    "future_object",
                    "rename_fields",
                    "future_field",
                    "directive",
                ];
                assert_eq!(messages.len(), expected.len(), "{messages:?}");
                for (message, option) in messages.iter().zip(expected) {
                    assert!(
                        message.contains(&format!("#[graphql({option})]")),
                        "{message}"
                    );
                }
            }
        }
    }

    #[test]
    fn owned_options_cannot_bypass_field_parsing() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            let input: DeriveInput = syn::parse_quote! {
                #[graphql_entity(backend = #backend, table = "records", plural = "Records")]
                struct Record {
                    #[primary_key] id: i64,
                    #[graphql(r#skip_output, skip_input, derived(name = "alias"), owned)]
                    #[r#graphql(skip)]
                    value: String,
                    #[graphql(skip, cache_control(private), future::option)]
                    #[relation(target = "Record", from = "id", to = "id", emit_fk = false)]
                    related: Option<Box<Record>>,
                }
            };
            let errors = generate_graphql_entity(&input).unwrap_err();
            let messages: Vec<_> = errors.into_iter().map(|e| e.to_string()).collect();
            assert_eq!(messages.len(), 7, "{messages:?}");
            assert!(messages[0].contains("without raw identifiers"));
            assert!(messages[4].contains("without raw identifiers"));
            assert!(messages[5].contains("cache_control"));
            assert!(messages[6].contains("future"));
        }
    }

    #[test]
    fn scalar_output_metadata_follows_ownership_and_effective_flags() {
        for (attribute, delegated_readable, owned_readable) in [
            ("", true, true),
            ("#[graphql(skip)]", false, false),
            ("#[graphql(skip = true)]", false, false),
            ("#[graphql(skip = false)]", true, true),
            ("#[graphql(skip_output)]", false, false),
            ("#[graphql(skip_output = true)]", false, false),
            ("#[graphql(skip_output = false)]", true, true),
            (
                "#[graphql(derived(name = \"alias\", into = \"String\"))]",
                true,
                true,
            ),
            (
                "#[graphql(skip, derived(name = \"alias\", into = \"String\"))]",
                false,
                false,
            ),
            ("#[serde(skip_serializing)]", true, true),
            ("#[graphql(skip_input, secret)]", true, true),
        ] {
            let field = syn::Field::parse_named
                .parse_str(&format!("{attribute} value: String"))
                .unwrap();
            let metadata = parse_field_metadata(&field).unwrap();
            assert_eq!(
                scalar_output_is_readable(&field, &metadata, false, &[]),
                delegated_readable,
                "{attribute}"
            );
            assert_eq!(
                scalar_output_is_readable(&field, &metadata, true, &[]),
                owned_readable,
                "{attribute}"
            );
            assert_eq!(metadata.graphql_readable(), owned_readable, "{attribute}");
        }
        let field: syn::Field = syn::parse_quote!(value: String);
        let metadata = parse_field_metadata(&field).unwrap();
        for object in [
            syn::parse_quote!(#[graphql(visible = false)]),
            syn::parse_quote!(#[graphql(visible = "visible_to_reader")]),
            syn::parse_quote!(#[graphql(guard = "Guard")]),
        ] {
            assert!(!scalar_output_is_readable(
                &field,
                &metadata,
                false,
                &[object]
            ));
        }
        for field in [
            syn::parse_quote!(#[graphql_orm(private)] value: String),
            syn::parse_quote!(#[graphql_orm(read = false)] value: String),
            syn::parse_quote!(#[input_only] value: String),
            syn::parse_quote!(#[graphql_orm(read_policy = "policy")] value: String),
        ] {
            let metadata = parse_field_metadata(&field).unwrap();
            for owns_output in [false, true] {
                assert!(!scalar_output_is_readable(
                    &field,
                    &metadata,
                    owns_output,
                    &[]
                ));
            }
        }
    }

    #[test]
    fn only_effective_object_skips_satisfy_visibility() {
        for (attribute, skipped) in [
            ("#[graphql(skip)]", true),
            ("#[graphql(skip = true)]", true),
            ("#[graphql(skip = false)]", false),
            ("#[graphql(visible = false, skip)]", true),
            ("#[graphql(skip_output)]", true),
            ("#[graphql(skip_output = true)]", true),
            ("#[graphql(skip_output = false)]", false),
            ("#[graphql(visible = false)]", false),
        ] {
            let field: syn::Field = syn::Field::parse_named
                .parse_str(&format!("{attribute} hidden: String"))
                .unwrap();
            assert_eq!(
                parse_field_metadata(&field).unwrap().graphql_object_skip,
                skipped
            );
        }
    }

    #[test]
    fn unreadable_simple_object_fields_require_skips() {
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            for (object_attrs, mode) in [
                ("#[graphql(complex)]", ""),
                ("", ", schema_only = true"),
                ("#[graphql(complex)]", ", schema_only = true"),
            ] {
                for attribute in [
                    "#[graphql_orm(private)]",
                    "#[graphql_orm(read = false)]",
                    "#[input_only]",
                ] {
                    let input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attrs}
                    #[graphql_entity(backend = "{backend}", table = "records", plural = "Records" {mode})]
                    struct Record {{
                        #[primary_key]
                        #[filterable(type = "string")]
                        #[sortable]
                        id: String,
                        label: String,
                        {attribute}
                        hidden: String,
                    }}
                "#
                ))
                .unwrap();
                    let error = generate_entity_impl(&input, false, false).unwrap_err();
                    assert!(error.to_string().contains("unreadable SimpleObject field"));
                }
            }
        }
    }
}

#[cfg(test)]
mod default_sort_tests {
    use super::*;
    #[cfg(feature = "sqlite")]
    use syn::parse_quote;

    #[test]
    fn primary_key_default_sort_renders_every_key_column_per_backend() {
        assert_eq!(
            primary_key_default_sort(BackendKind::Sqlite, &["region".into(), "slot".into()]),
            "region, slot"
        );
        // Reserved or spaced physical names stay valid SQL.
        assert_eq!(
            primary_key_default_sort(BackendKind::Postgres, &["order".into(), "line no".into()]),
            "\"order\", \"line no\""
        );
        // MSSQL key identities are already bracketed and are not re-quoted.
        let keys =
            ["region", "slot"].map(|key| backend_quote_identifier_path(BackendKind::Mssql, key));
        assert_eq!(
            primary_key_default_sort(BackendKind::Mssql, &keys),
            "[region], [slot]"
        );
        assert_eq!(
            primary_key_default_sort(
                BackendKind::Mssql,
                &[backend_quote_identifier_path(BackendKind::Mssql, "id")]
            ),
            "[id]"
        );
    }

    #[test]
    fn explicit_default_sort_renders_each_term_per_backend() {
        for (backend, literal, expected) in [
            (
                BackendKind::Sqlite,
                r#" "line, no" desc , order ASC, id "#,
                r#""line, no" desc, "order" ASC, id"#,
            ),
            (
                BackendKind::Postgres,
                r#" "line, no" desc , order ASC, id "#,
                r#""line, no" desc, "order" ASC, id"#,
            ),
            (
                BackendKind::Mssql,
                " [line, no] desc , order ASC, id ",
                "[line, no] desc, [order] ASC, [id]",
            ),
            (
                BackendKind::Mssql,
                "[a]],b],records.id",
                "[a]],b], [records].[id]",
            ),
        ] {
            let literal = syn::LitStr::new(literal, proc_macro2::Span::call_site());
            let columns = ["line, no", "order", "id", "a],b"].map(str::to_owned);
            assert_eq!(
                render_default_sort(backend, "records", &literal, &columns)
                    .unwrap()
                    .sql,
                expected,
            );
        }
    }

    #[test]
    fn explicit_default_sort_rejects_malformed_terms() {
        let columns = ["id", "a"].map(str::to_owned);
        for backend in [
            BackendKind::Sqlite,
            BackendKind::Postgres,
            BackendKind::Mssql,
        ] {
            for raw in [
                "id; DROP TABLE x",
                "id--",
                "id/**/ASC",
                "",
                "id,",
                "other_table.id",
                r#""a"""#,
                "[a]]",
            ] {
                let literal = syn::LitStr::new(raw, proc_macro2::Span::call_site());
                assert!(
                    render_default_sort(backend, "records", &literal, &columns).is_err(),
                    "{} accepted {raw:?}",
                    backend.name()
                );
            }
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn id_default_expansion_is_byte_identical_to_explicit_id() {
        let implicit: DeriveInput = parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records")]
            struct Record {
                #[primary_key]
                #[sortable]
                id: String,
            }
        };
        let explicit: DeriveInput = parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records", default_sort = "id")]
            struct Record {
                #[primary_key]
                #[sortable]
                id: String,
            }
        };
        assert_eq!(
            generate_graphql_entity(&implicit).unwrap().to_string(),
            generate_graphql_entity(&explicit).unwrap().to_string(),
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn default_sort_rejects_empty_comments_separators_and_control_chars() {
        for bad in [
            "",
            "   ",
            "id ASC; DROP TABLE records",
            "id ASC -- comment",
            "id ASC /* comment */",
            "id ASC */",
            "id\0ASC",
        ] {
            let input: DeriveInput = parse_quote! {
                #[graphql_entity(backend = "sqlite", table = "records", default_sort = #bad)]
                struct Record {
                    #[primary_key]
                    id: String,
                }
            };
            let err = generate_graphql_entity(&input)
                .expect_err(&format!("expected default_sort `{bad:?}` to fail"))
                .to_string();
            assert!(
                err.contains("default_sort expects comma-separated columns"),
                "{bad:?}: {err}"
            );
        }

        for ok in ["id\nASC", "id\tDESC,\r\n  id ASC"] {
            let input: DeriveInput = parse_quote! {
                #[graphql_entity(backend = "sqlite", table = "records", default_sort = #ok)]
                struct Record {
                    #[primary_key]
                    id: String,
                }
            };
            generate_graphql_entity(&input).unwrap_or_else(|err| {
                panic!("expected multi-line default_sort `{ok:?}` to succeed: {err}")
            });
        }
    }

    #[cfg(feature = "postgres")]
    #[test]
    fn spatial_rejects_unknown_nested_option() {
        let input: DeriveInput = syn::parse_quote! {
            #[graphql_entity(backend = "postgres", table = "places")]
            struct Place {
                #[primary_key]
                id: String,
                #[graphql_orm(spatial(kind = "geometry", unknown_flag))]
                location: serde_json::Value,
            }
        };
        let err = generate_graphql_entity(&input)
            .expect_err("unknown spatial option must fail")
            .to_string();
        assert!(
            err.contains("unsupported spatial option; expected kind, geometry_type, srid, index, or index_method"),
            "{err}"
        );
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn implicit_id_key_uses_its_physical_column() {
        let input: DeriveInput = parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records")]
            struct Record {
                #[graphql_orm(db_column = "record_key")]
                id: String,
                label: String,
            }
        };
        let generated = generate_graphql_entity(&input).unwrap().to_string();
        assert!(
            generated.contains("const DEFAULT_SORT : & 'static str = \"record_key\""),
            "{generated}"
        );
        assert!(
            generated
                .contains("const PRIMARY_KEYS : & 'static [& 'static str] = & [\"record_key\"]"),
            "{generated}"
        );
    }

    /// #1617 review: a composite key written through generated GraphQL
    /// creates is host-supplied even when its first column is named `id`, so a
    /// hidden `id` key column is reported as a hidden `Create<E>Input` member.
    #[cfg(feature = "sqlite")]
    #[test]
    fn composite_writes_report_hidden_id_key_in_create_input() {
        for hidden in [
            quote! { #[graphql_orm(classification = "secret")] },
            quote! { #[graphql_orm(non_exportable)] },
        ] {
            for (shapes, expected) in [
                (Some("create"), true),
                (Some("create,update,delete"), true),
                (None, false),
            ] {
                let shapes = shapes.map(|shapes| quote! { , mutation_shapes = #shapes });
                let input: DeriveInput = parse_quote! {
                    #[graphql_entity(
                        backend = "sqlite",
                        table = "ledger_lines",
                        plural = "LedgerLines",
                        default_sort = "id ASC, line_no ASC"
                        #shapes
                    )]
                    struct LedgerLine {
                        #[primary_key]
                        #hidden
                        id: String,
                        #[primary_key]
                        line_no: i64,
                        note: String,
                    }
                };
                let generated = generate_graphql_entity(&input).unwrap().to_string();
                let create_id = "GraphqlGeneratedInputKind :: Create , input_type : :: std :: string :: String :: from (\"CreateLedgerLineInput\") , field_name : :: std :: string :: String :: from (\"id\")";
                assert_eq!(
                    generated.contains(create_id),
                    expected,
                    "{hidden} {shapes:?}: {generated}"
                );
            }
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn composite_key_default_follows_declaration_order() {
        let input: DeriveInput = parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "allocations")]
            struct Allocation {
                #[primary_key]
                #[graphql_orm(db_column = "slot_number")]
                slot: i64,
                #[primary_key]
                region: String,
            }
        };
        let generated = generate_graphql_entity(&input).unwrap().to_string();
        assert!(
            generated.contains("const DEFAULT_SORT : & 'static str = \"slot_number, region\""),
            "{generated}"
        );
    }
}

#[cfg(test)]
mod attribute_composition_tests {
    use super::*;
    use syn::parse::Parser;
    use syn::parse_quote;

    #[test]
    fn complex_is_found_in_any_option_order() {
        for attrs in [
            vec![parse_quote!(#[graphql(rename_fields = "PascalCase", complex)])],
            vec![parse_quote!(#[graphql(complex, rename_fields = "PascalCase")])],
            vec![
                parse_quote!(#[graphql(rename_fields = "PascalCase")]),
                parse_quote!(#[graphql(complex)]),
            ],
            vec![
                parse_quote!(#[graphql(guard = "Guard::new()", concrete(name = "A", params(i32)), complex)]),
            ],
        ] {
            let attrs: Vec<syn::Attribute> = attrs;
            assert!(has_graphql_complex(&attrs).unwrap());
        }
        let plain: Vec<syn::Attribute> =
            vec![parse_quote!(#[graphql(rename_fields = "PascalCase")])];
        assert!(!has_graphql_complex(&plain).unwrap());
        let malformed: Vec<syn::Attribute> =
            vec![parse_quote!(#[graphql(rename_fields = "PascalCase" complex)])];
        assert!(has_graphql_complex(&malformed).is_err());
    }

    #[test]
    fn entity_options_follow_foreign_options_with_values() {
        let input: DeriveInput = parse_quote! {
            #[graphql_entity(table = "records")]
            #[graphql(concrete(name = "Record", params(i32)), rename_fields = "snake_case")]
            #[serde(tag = "kind", rename_all = "camelCase")]
            struct Record {
                #[primary_key]
                id: String,
            }
        };
        let metadata = parse_entity_metadata(&input.attrs).unwrap();
        assert_eq!(
            metadata.graphql_rename_fields.as_deref(),
            Some("snake_case")
        );
        assert_eq!(metadata.serde_rename_all.as_deref(), Some("camelCase"));
    }

    #[test]
    fn field_options_follow_foreign_options_with_values() {
        let field: Field = Field::parse_named
            .parse2(quote::quote! {
                #[graphql(deprecation = "replaced", validator(min_length = 1), name = "renamed")]
                #[serde(skip_serializing_if = "String::is_empty", rename = "serdeName")]
                label: String
            })
            .unwrap();
        let meta = parse_field_metadata(&field).unwrap();
        assert_eq!(meta.graphql_name.as_deref(), Some("renamed"));
        assert_eq!(meta.serde_name.as_deref(), Some("serdeName"));

        let field: Field = Field::parse_named
            .parse2(quote::quote! {
                #[graphql(skip = false)]
                #[serde(rename(serialize = "a", deserialize = "b"))]
                label: String
            })
            .unwrap();
        let meta = parse_field_metadata(&field).unwrap();
        // `skip = false` keeps the legacy input exclusion (skip_false_compat_ui).
        assert!(meta.graphql_skip && meta.skip_input);
        assert!(!meta.graphql_object_skip);
        assert_eq!(meta.serde_name, None);
    }

    /// #405: a valued `SimpleObject` option before `name` must not hide it.
    #[test]
    fn graphql_name_is_found_in_any_option_order() {
        for tokens in [
            quote::quote! { #[graphql(skip = false, name = "publicAlias")] label: String },
            quote::quote! { #[graphql(name = "publicAlias", skip = false)] label: String },
            quote::quote! { #[graphql(skip_output = false, name = "publicAlias")] label: String },
            quote::quote! { #[graphql(name = "publicAlias", skip_output = false)] label: String },
            quote::quote! { #[graphql(visible = false, name = "publicAlias")] label: String },
            quote::quote! { #[graphql(visible = "visible_fn", name = "publicAlias")] label: String },
            quote::quote! { #[graphql(name = "publicAlias", visible = false)] label: String },
            quote::quote! { #[graphql(skip = false)] #[graphql(name = "publicAlias")] label: String },
            quote::quote! { #[graphql(guard = "Guard::new()", skip = false, name = "publicAlias")] label: String },
        ] {
            let field: Field = Field::parse_named.parse2(tokens.clone()).unwrap();
            let meta = parse_field_metadata(&field).unwrap();
            assert_eq!(
                meta.graphql_name.as_deref(),
                Some("publicAlias"),
                "{tokens}"
            );
            // `skip = false` keeps its documented legacy input exclusion.
            let has_skip = tokens.to_string().contains("skip =");
            assert_eq!(meta.skip_input, has_skip, "{tokens}");
        }
    }

    #[test]
    fn owned_field_attributes_reject_unknown_or_malformed_options() {
        for tokens in [
            quote::quote! { #[backup(encrypt)] label: String },
            quote::quote! { #[backup(include, redact)] label: String },
            quote::quote! { #[backup()] label: String },
            quote::quote! { #[transform(write = "lower", encode = "x")] label: String },
            quote::quote! { #[transform()] label: String },
            quote::quote! { #[filterable(type = "string", strict)] label: String },
            quote::quote! { #[filterable()] label: String },
            quote::quote! { #[filterable = "string"] label: String },
            quote::quote! { #[filterable(type = "string", type = "int")] label: String },
            quote::quote! { #[db_column] label: String },
            quote::quote! { #[db_column("label_col")] label: String },
            quote::quote! { #[db_column = 123] label: String },
            quote::quote! { #[primary_key = true] label: String },
            quote::quote! { #[primary_key(auto)] label: String },
            quote::quote! { #[sortable = true] label: String },
            quote::quote! { #[unique = true] label: String },
            quote::quote! { #[skip_db = true] label: String },
            quote::quote! { #[date_field = true] label: String },
            quote::quote! { #[boolean_field = true] label: String },
            quote::quote! { #[json_field = true] label: String },
            quote::quote! { #[input_only = true] label: String },
            quote::quote! { #[index(columns = ["label"])] label: String },
            quote::quote! { #[unique_index(columns = ["label"])] label: String },
            quote::quote! { #[graphql_orm()] label: String },
            quote::quote! { #[graphql_orm(unknown_flag)] label: String },
            quote::quote! { #[graphql_orm(spatial(kind = "geometry", unknown_flag))] label: serde_json::Value },
            quote::quote! { #[graphql(name = "a" skip)] label: String },
            quote::quote! { #[serde(rename = 3)] label: String },
        ] {
            let field: Field = Field::parse_named.parse2(tokens.clone()).unwrap();
            assert!(parse_field_metadata(&field).is_err(), "{tokens}");
        }
    }

    #[test]
    fn owned_entity_attributes_reject_unknown_and_legacy_noop_forms() {
        for input in [
            parse_quote! {
                #[graphql_entity(table = "records", unknown_flag)]
                struct Record { #[primary_key] id: String }
            },
            parse_quote! {
                #[repository_entity(table = "records", unknown_flag)]
                struct Record { #[primary_key] id: String }
            },
            parse_quote! {
                #[graphql_entity(table = "records")]
                #[graphql_orm(unknown_flag)]
                struct Record { #[primary_key] id: String }
            },
            parse_quote! {
                #[graphql_entity(table = "records")]
                #[graphql_orm()]
                struct Record { #[primary_key] id: String }
            },
            parse_quote! {
                #[graphql_entity(table = "records")]
                #[index(columns = ["id"])]
                struct Record { #[primary_key] id: String }
            },
            parse_quote! {
                #[graphql_entity(table = "records")]
                #[unique_index(columns = ["id"])]
                struct Record { #[primary_key] id: String }
            },
        ] {
            let input: DeriveInput = input;
            assert!(
                parse_entity_metadata(&input.attrs).is_err(),
                "{}",
                quote::quote!(#input)
            );
        }
    }

    #[cfg(feature = "mssql")]
    #[test]
    fn mssql_rejects_all_search_declarations() {
        let cases: Vec<(&str, DeriveInput)> = vec![
            (
                "entity search(index = true)",
                parse_quote! {
                    #[graphql_entity(backend = "mssql", table = "records")]
                    #[graphql_orm(search(index = true))]
                    struct Record {
                        #[primary_key]
                        id: String,
                    }
                },
            ),
            (
                "entity search(index = false)",
                parse_quote! {
                    #[graphql_entity(backend = "mssql", table = "records")]
                    #[graphql_orm(search(index = false))]
                    struct Record {
                        #[primary_key]
                        id: String,
                    }
                },
            ),
            (
                "entity search(language)",
                parse_quote! {
                    #[graphql_entity(backend = "mssql", table = "records")]
                    #[graphql_orm(search(language = "english"))]
                    struct Record {
                        #[primary_key]
                        id: String,
                    }
                },
            ),
            (
                "query_shapes containing search",
                parse_quote! {
                    #[graphql_entity(backend = "mssql", table = "records", query_shapes = "list,search")]
                    struct Record {
                        #[primary_key]
                        id: String,
                    }
                },
            ),
            (
                "field searchable",
                parse_quote! {
                    #[graphql_entity(backend = "mssql", table = "records")]
                    struct Record {
                        #[primary_key]
                        id: String,
                        #[graphql_orm(searchable(weight = "A"))]
                        title: String,
                    }
                },
            ),
            (
                "field search_json",
                parse_quote! {
                    #[graphql_entity(backend = "mssql", table = "records")]
                    struct Record {
                        #[primary_key]
                        id: String,
                        #[graphql_orm(json, search_json(path = "$.summary", weight = "C"))]
                        payload: serde_json::Value,
                    }
                },
            ),
            (
                "field search_relation",
                parse_quote! {
                    #[graphql(complex)]
                    #[graphql_entity(backend = "mssql", table = "records")]
                    struct Record {
                        #[primary_key]
                        id: String,
                        #[graphql(skip)]
                        #[graphql_orm(search_relation(fields = ["label"]))]
                        #[relation(target = "Label", from = "id", to = "record_id", multiple, emit_fk = false)]
                        labels: Vec<Label>,
                    }
                },
            ),
            (
                "field allow_search_document",
                parse_quote! {
                    #[graphql_entity(backend = "mssql", table = "records")]
                    struct Record {
                        #[primary_key]
                        id: String,
                        #[graphql_orm(private, allow_search_document)]
                        label: String,
                    }
                },
            ),
        ];
        for (label, input) in cases {
            let entity_err = generate_graphql_entity(&input)
                .expect_err(&format!("expected entity error for {label}"));
            assert!(
                entity_err.to_string().contains("mssql"),
                "unexpected entity error for {label}: {entity_err}"
            );
            let schema_err = generate_graphql_schema_entity(&input)
                .expect_err(&format!("expected schema entity error for {label}"));
            assert!(
                schema_err.to_string().contains("mssql"),
                "unexpected schema entity error for {label}: {schema_err}"
            );
            let ops_err = crate::operations::generate_graphql_operations(&input)
                .expect_err(&format!("expected operations error for {label}"));
            assert!(
                ops_err.to_string().contains("mssql"),
                "unexpected operations error for {label}: {ops_err}"
            );
        }

        let op_auth_input: DeriveInput = parse_quote! {
            #[graphql_entity(backend = "mssql", table = "records")]
            #[graphql_orm(operation_authorization(categories = ["search"], all_scopes = ["records:read"]))]
            struct Record {
                #[primary_key]
                id: String,
            }
        };
        let ops_err = crate::operations::generate_graphql_operations(&op_auth_input)
            .expect_err("expected operation_authorization search error on mssql");
        assert!(
            ops_err.to_string().contains("mssql"),
            "unexpected operation_authorization error: {ops_err}"
        );
    }
}

#[cfg(test)]
mod declared_column_tests {
    use super::generate_graphql_entity;

    #[test]
    fn refuses_ambiguous_dotted_db_columns() {
        for column in ["records.value", r#""records"."value""#, ".value", "value."] {
            let input = syn::parse_quote! {
                #[graphql_entity(table = "records")]
                struct Record {
                    #[primary_key]
                    #[sortable]
                    id: i64,
                    #[graphql_orm(db_column = #column)]
                    value: String,
                }
            };
            let Err(error) = generate_graphql_entity(&input) else {
                panic!("accepted ambiguous column {column}");
            };
            assert!(
                error.to_string().contains("one physical column"),
                "{column}: {error}"
            );
        }
    }

    #[test]
    fn server_only_key_relations_refuse_foreign_key_emission() {
        for backend in crate::backend::enabled_backends() {
            let backend_name = backend.name();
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
                let input: syn::DeriveInput = syn::parse_str(&format!(
                    r#"
                    #[graphql_entity(backend = "{backend_name}", table = "sources", plural = "Sources")]
                    struct Source {{
                        #[primary_key]
                        id: i32,
                        target_id: i32,
                        #[graphql_orm(private)]
                        partition: i32,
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
                let error = generate_graphql_entity(&input)
                    .expect_err("server_only_key with foreign-key emission must be refused");
                assert!(
                    error.to_string().contains(expected),
                    "{backend_name} ({extra_opts}): {error}"
                );
            }

            for (extra_opts, field_ty) in [
                (", emit_fk = false", "Option<Target>"),
                (", multiple", "Vec<Target>"),
                (", multiple, emit_fk = false", "Vec<Target>"),
            ] {
                let input: syn::DeriveInput = syn::parse_str(&format!(
                    r#"
                    #[graphql_entity(backend = "{backend_name}", table = "sources", plural = "Sources")]
                    struct Source {{
                        #[primary_key]
                        id: i32,
                        target_id: i32,
                        #[graphql_orm(private)]
                        partition: i32,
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
                let tokens = generate_graphql_entity(&input)
                    .expect("server_only_key without foreign-key emission should expand")
                    .to_string();
                let relation = tokens.split("RelationMetadata {").nth(1).unwrap();
                assert!(
                    relation.contains("RelationKeyVisibility :: Public")
                        && relation.contains("RelationKeyVisibility :: ServerOnly"),
                    "{backend_name} ({extra_opts}): {relation}"
                );
                assert!(
                    relation.contains("emit_foreign_key : false"),
                    "{backend_name} ({extra_opts}): {relation}"
                );
            }

            let internal_input: syn::DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(backend = "{backend_name}", table = "sources", plural = "Sources")]
                struct Source {{
                    #[primary_key]
                    id: i32,
                    target_id: i32,
                    #[graphql_orm(private)]
                    binding: i32,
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
            let internal_tokens = generate_graphql_entity(&internal_input)
                .expect("internal_key without foreign-key emission should expand")
                .to_string();
            let internal_relation = internal_tokens.split("RelationMetadata {").nth(1).unwrap();
            assert!(
                internal_relation.contains("RelationKeyVisibility :: Public")
                    && internal_relation.contains("RelationKeyVisibility :: Internal")
                    && !internal_relation.contains("RelationKeyVisibility :: ServerOnly"),
                "{backend_name} internal_key: {internal_relation}"
            );
            assert!(
                internal_relation.contains("emit_foreign_key : false"),
                "{backend_name} internal_key: {internal_relation}"
            );
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod scalar_object_tests {
    use super::*;

    #[test]
    fn ordinary_generated_object_uses_shared_scalar_dispatch() {
        let input = syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records")]
            struct Record {
                #[primary_key]
                id: String,
                value: Option<i64>,
            }
        };
        let output = generate_graphql_entity(&input).unwrap().to_string();
        assert!(output.contains("wrapper_object :: resolve_scalar_object"));
        assert!(!output.contains("async fn value"));
        assert!(!output.contains("async_graphql :: Object]"));
    }

    #[test]
    fn objects_with_version_spatial_and_node_id_use_shared_scalar_dispatch() {
        let version_input = syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records", node_id)]
            struct Record {
                #[primary_key]
                id: String,
                #[graphql_orm(version = "managed", default = "0")]
                version: i64,
            }
        };
        let output = generate_graphql_entity(&version_input).unwrap().to_string();
        assert!(output.contains("wrapper_object :: resolve_scalar_object"));
        assert!(!output.contains("async_graphql :: Object]"));

        let spatial_input = syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records", node_id)]
            struct Record {
                #[primary_key]
                id: String,
                #[graphql_orm(spatial(kind = "geometry", geometry_type = "Point", srid = 4326))]
                geometry: serde_json::Value,
            }
        };
        if cfg!(feature = "spatial") {
            let output = generate_graphql_entity(&spatial_input).unwrap().to_string();
            assert!(output.contains("wrapper_object :: resolve_scalar_object"));
            assert!(!output.contains("async_graphql :: Object]"));
        } else {
            let err = generate_graphql_entity(&spatial_input).unwrap_err();
            assert!(
                err.to_string()
                    .contains("spatial fields require the graphql-orm spatial feature"),
                "unexpected error: {err}"
            );
        }
    }

    #[test]
    fn objects_with_federation_keys_and_derived_scalars_use_shared_scalar_dispatch() {
        let federated = generate_graphql_entity(&syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "records", federation_key)]
            struct Record {
                #[primary_key]
                id: String,
                label: String,
            }
        })
        .unwrap()
        .to_string();
        assert!(federated.contains("wrapper_object :: resolve_scalar_object"));
        assert!(!federated.contains("async fn label"));
        assert!(!federated.contains("async_graphql :: Object]"));

        for expr in [
            "CASE WHEN score >= 100 THEN 'high' ELSE 'low' END",
            "CASE WHEN expires_at <= :now THEN 'expired' ELSE 'active' END",
        ] {
            let derived = generate_graphql_entity(&syn::parse_quote! {
                #[graphql_entity(backend = "sqlite", table = "records", federation_key)]
                #[graphql_orm(derived_scalar(
                    name = "status_tier",
                    expression = #expr,
                    read_policy = "record.status.read",
                    description = "Computed status."
                ))]
                struct Record {
                    #[primary_key]
                    id: String,
                    score: i64,
                    expires_at: i64,
                }
            })
            .unwrap()
            .to_string();
            assert!(derived.contains("scalar_object :: resolve_context_scalar_object"));
            assert!(!derived.contains("async fn status_tier"));
            assert!(!derived.contains("async_graphql :: Object]"));
        }
    }

    #[test]
    fn search_language_validation_matches_runtime_rule() {
        for valid in ["english", "simple", "custom_cfg_2"] {
            let input = syn::parse_quote! {
                #[graphql_entity(backend = "sqlite", table = "records")]
                #[graphql_orm(search(index = true, language = #valid))]
                struct Record {
                    #[primary_key]
                    id: String,
                    #[graphql_orm(searchable(weight = "A"))]
                    title: String,
                }
            };
            assert!(
                generate_graphql_entity(&input).is_ok(),
                "expected valid search language `{valid}` to succeed"
            );
        }
        let too_long = "a".repeat(64);
        for invalid in ["", "English", "not a configuration", "1english", &too_long] {
            let input = syn::parse_quote! {
                #[graphql_entity(backend = "sqlite", table = "records")]
                #[graphql_orm(search(index = true, language = #invalid))]
                struct Record {
                    #[primary_key]
                    id: String,
                    #[graphql_orm(searchable(weight = "A"))]
                    title: String,
                }
            };
            let error = generate_graphql_entity(&input).expect_err(&format!(
                "expected invalid search language `{invalid}` to fail"
            ));
            assert!(
                error.to_string().contains("search language"),
                "unexpected error for `{invalid}`: {error}"
            );
        }
    }

    #[test]
    fn externally_owned_restricted_graphql_outputs_cannot_be_searchable() {
        let restricted_attrs = [
            "#[graphql(skip)]",
            "#[graphql(skip = true)]",
            "#[graphql(skip_output)]",
            "#[graphql(skip_output = true)]",
            "#[graphql(visible = false)]",
            "#[graphql(visible = \"can_view\")]",
            "#[graphql(guard = \"AdminGuard\")]",
            "#[graphql(inaccessible)]",
            "#[graphql(flatten)]",
        ];
        for (object_attr, mode) in [("#[graphql(complex)]", ""), ("", ", schema_only = true")] {
            for field_attr in restricted_attrs {
                let searchable_input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attr}
                    #[graphql_entity(backend = "sqlite", table = "records", plural = "Records" {mode})]
                    #[graphql_orm(search(index = true))]
                    struct Record {{
                        #[primary_key]
                        #[sortable]
                        id: String,
                        {field_attr}
                        #[graphql_orm(searchable(weight = "A"))]
                        restricted: String,
                    }}
                    "#
                ))
                .unwrap();
                let err = generate_graphql_entity(&searchable_input).expect_err(&format!(
                    "expected `{field_attr}` with `{object_attr}{mode}` to reject searchable"
                ));
                assert!(
                    err.to_string()
                        .contains("unreadable fields cannot be full-text searchable"),
                    "{err}"
                );

                let search_json_input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attr}
                    #[graphql_entity(backend = "sqlite", table = "records", plural = "Records" {mode})]
                    #[graphql_orm(search(index = true))]
                    struct Record {{
                        #[primary_key]
                        #[sortable]
                        id: String,
                        {field_attr}
                        #[graphql_orm(json)]
                        #[graphql_orm(search_json(path = "$.summary", weight = "C"))]
                        restricted: Content,
                    }}
                    "#
                ))
                .unwrap();
                let err = generate_graphql_entity(&search_json_input).expect_err(&format!(
                    "expected `{field_attr}` with `{object_attr}{mode}` to reject search_json"
                ));
                assert!(
                    err.to_string()
                        .contains("unreadable fields cannot use full-text search_json paths"),
                    "{err}"
                );
            }

            // Static read_policy paired with a search policy stays accepted when
            // `#[graphql_policy_object]` enforces FieldPolicy on the SimpleObject
            // without adding a custom object guard.
            let policy_input: DeriveInput = syn::parse_str(&format!(
                r#"
                {object_attr}
                #[graphql_orm_policy_object]
                #[graphql(guard = "::graphql_orm::graphql::orm::EntityFieldPolicyGuard::<_, ::graphql_orm::graphql::orm::SqliteBackend>::new(self)")]
                #[graphql_entity(backend = "sqlite", table = "records", plural = "Records" {mode})]
                #[graphql_orm(search(index = true))]
                struct Record {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    #[graphql_orm(read_policy = "record.secret.read")]
                    #[graphql_orm(searchable(weight = "A", policy = "record.secret.search"))]
                    secret: String,
                }}
                "#
            ))
            .unwrap();
            assert!(
                generate_graphql_entity(&policy_input).is_ok(),
                "read_policy + searchable(policy) under graphql_policy_object must remain accepted for `{object_attr}{mode}`"
            );

            // Adding a custom object guard alongside graphql_policy_object is
            // still rejected because custom guards are not enforced by search.
            let combined_guard_input: DeriveInput = syn::parse_str(&format!(
                r#"
                {object_attr}
                #[graphql_orm_policy_object]
                #[graphql(guard = "::graphql_orm::async_graphql::GuardExt::and(AdminGuard, ::graphql_orm::graphql::orm::EntityFieldPolicyGuard::<_, ::graphql_orm::graphql::orm::SqliteBackend>::new(self))")]
                #[graphql_entity(backend = "sqlite", table = "records", plural = "Records" {mode})]
                #[graphql_orm(search(index = true))]
                struct Record {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    #[graphql_orm(searchable(weight = "A"))]
                    title: String,
                }}
                "#
            ))
            .unwrap();
            assert!(
                generate_graphql_entity(&combined_guard_input).is_err(),
                "custom object guard combined with graphql_policy_object must still be rejected for `{object_attr}{mode}`"
            );

            // Explicitly un-hidden output attributes remain accepted.
            for allowed_attr in [
                "#[graphql(skip = false)]",
                "#[graphql(skip_output = false)]",
                "#[graphql(visible = true)]",
                "#[graphql(inaccessible = false)]",
            ] {
                let allowed_input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attr}
                    #[graphql_entity(backend = "sqlite", table = "records", plural = "Records" {mode})]
                    #[graphql_orm(search(index = true))]
                    struct Record {{
                        #[primary_key]
                        #[sortable]
                        id: String,
                        {allowed_attr}
                        #[graphql_orm(searchable(weight = "A"))]
                        public_title: String,
                    }}
                    "#
                ))
                .unwrap();
                assert!(
                    generate_graphql_entity(&allowed_input).is_ok(),
                    "expected `{allowed_attr}` with `{object_attr}{mode}` to be accepted"
                );
            }
        }
    }

    #[test]
    fn search_document_field_names_exclude_externally_owned_restricted_outputs() {
        let restricted_attrs = [
            "#[graphql(skip)]",
            "#[graphql(skip = true)]",
            "#[graphql(skip_output)]",
            "#[graphql(skip_output = true)]",
            "#[graphql(visible = false)]",
            "#[graphql(visible = \"can_view\")]",
            "#[graphql(guard = \"AdminGuard\")]",
            "#[graphql(inaccessible)]",
            "#[graphql(flatten)]",
        ];
        for (entity_attr, object_attr, mode) in [
            ("graphql_entity", "#[graphql(complex)]", ""),
            ("graphql_entity", "", ", schema_only = true"),
            ("repository_entity", "", ""),
        ] {
            for field_attr in restricted_attrs {
                let input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attr}
                    #[{entity_attr}(backend = "sqlite", table = "labels", plural = "Labels" {mode})]
                    struct Label {{
                        #[primary_key]
                        id: String,
                        {field_attr}
                        hidden_value: String,
                    }}
                    "#
                ))
                .unwrap();
                let tokens = generate_graphql_entity(&input).unwrap().to_string();
                let eligible = tokens
                    .split("__GOM_SEARCH_DOCUMENT_FIELD_NAMES")
                    .nth(1)
                    .unwrap()
                    .split(';')
                    .next()
                    .unwrap();
                assert!(
                    !eligible.contains("\"hidden_value\""),
                    "expected `{field_attr}` with `{entity_attr}{object_attr}{mode}` to exclude hidden_value from __GOM_SEARCH_DOCUMENT_FIELD_NAMES: {eligible}"
                );
            }

            // Struct-level visibility or custom guard also excludes target fields
            // from search documents unless explicitly opted in.
            for struct_attr in [
                "#[graphql(visible = false)]",
                "#[graphql(guard = \"AdminGuard\")]",
            ] {
                let input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attr}
                    {struct_attr}
                    #[{entity_attr}(backend = "sqlite", table = "labels", plural = "Labels" {mode})]
                    struct Label {{
                        #[primary_key]
                        id: String,
                        body: String,
                    }}
                    "#
                ))
                .unwrap();
                let tokens = generate_graphql_entity(&input).unwrap().to_string();
                let eligible = tokens
                    .split("__GOM_SEARCH_DOCUMENT_FIELD_NAMES")
                    .nth(1)
                    .unwrap()
                    .split(';')
                    .next()
                    .unwrap();
                assert!(
                    !eligible.contains("\"body\""),
                    "expected struct-level `{struct_attr}` with `{entity_attr}{object_attr}{mode}` to exclude body from __GOM_SEARCH_DOCUMENT_FIELD_NAMES: {eligible}"
                );
            }

            // Pure #[graphql_policy_object] object guard keeps ordinary readable fields eligible.
            let policy_input: DeriveInput = syn::parse_str(&format!(
                r#"
                {object_attr}
                #[graphql_orm_policy_object]
                #[graphql(guard = "::graphql_orm::graphql::orm::EntityFieldPolicyGuard::<_, ::graphql_orm::graphql::orm::SqliteBackend>::new(self)")]
                #[{entity_attr}(backend = "sqlite", table = "labels", plural = "Labels" {mode})]
                struct Label {{
                    #[primary_key]
                    id: String,
                    #[graphql_orm(read_policy = "label.body.read")]
                    body: String,
                    #[graphql(skip)]
                    skipped: String,
                }}
                "#
            ))
            .unwrap();
            let policy_tokens = generate_graphql_entity(&policy_input).unwrap().to_string();
            let policy_eligible = policy_tokens
                .split("__GOM_SEARCH_DOCUMENT_FIELD_NAMES")
                .nth(1)
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            assert!(
                policy_eligible.contains("\"body\"") && !policy_eligible.contains("\"skipped\""),
                "expected graphql_policy_object with `{entity_attr}{object_attr}{mode}` to keep body and exclude skipped: {policy_eligible}"
            );
        }
    }

    #[test]
    fn internal_key_excludes_allow_search_document_columns() {
        let input: DeriveInput = syn::parse_quote! {
            #[graphql_entity(backend = "sqlite", table = "labels", plural = "Labels")]
            struct Label {
                #[primary_key]
                id: String,
                #[graphql_orm(private, allow_search_document)]
                binding: String,
            }
        };
        let tokens = generate_graphql_entity(&input).unwrap().to_string();
        let certified = tokens
            .split("INTERNAL_UNREADABLE_COLUMNS")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert!(
            !certified.contains("\"binding\""),
            "column with allow_search_document must not be certified as internal_unreadable: {certified}"
        );
    }

    #[test]
    fn allow_search_document_requires_persisted_field() {
        for field in [
            quote! { #[skip_db] #[graphql_orm(allow_search_document)] transient: String },
            quote! {
                #[graphql_orm(allow_search_document)]
                #[relation(target = "Other", from = "id", to = "owner_id", multiple, emit_fk = false)]
                others: Vec<Other>
            },
        ] {
            let input: DeriveInput = syn::parse_quote! {
                #[graphql_entity(backend = "sqlite", table = "labels", plural = "Labels")]
                struct Label {
                    #[primary_key]
                    id: String,
                    #field,
                }
            };
            let err = generate_graphql_entity(&input)
                .expect_err("allow_search_document on non-persisted or relation field must fail");
            assert!(
                err.to_string()
                    .contains("allow_search_document) requires a persisted field"),
                "{err}"
            );
        }
    }

    #[test]
    fn search_relation_rejects_unexposed_and_guarded_relations() {
        // Plain GraphQLEntity owns #[Object] without relation resolvers, so a relation
        // field cannot be exposed on it and must fail closed.
        for field_attr in [
            "",
            "#[graphql(skip)]",
            "#[graphql(skip_output)]",
            "#[graphql(visible = false)]",
            "#[graphql(guard = \"AdminGuard\")]",
        ] {
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
                #[graphql_orm(search(index = true))]
                struct Note {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    {field_attr}
                    #[graphql_orm(search_relation(fields = ["label"]))]
                    #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
                    labels: Vec<Label>,
                }}
                "#
            ))
            .unwrap();
            let err = generate_graphql_entity(&input)
                .expect_err("plain GraphQLEntity search_relation must fail closed");
            assert!(
                err.to_string().contains(
                    if field_attr.contains("visible") || field_attr.contains("guard") {
                        "ORM-owned"
                    } else {
                        "search_relation"
                    }
                ),
                "unexpected error for plain GraphQLEntity `{field_attr}`: {err}"
            );
        }

        // Externally owned outputs reject field-level visible/guard/inaccessible/flatten
        // and struct-level visible/custom guard immediately.
        let always_rejected_field_attrs = [
            "#[graphql(visible = false)]",
            "#[graphql(visible = \"can_view\")]",
            "#[graphql(guard = \"AdminGuard\")]",
            "#[graphql(inaccessible)]",
            "#[graphql(flatten)]",
            "#[graphql(skip, visible = false)]",
            "#[graphql(skip, guard = \"AdminGuard\")]",
        ];
        for (entity_attr, object_attr, mode) in [
            ("graphql_entity", "#[graphql(complex)]", ""),
            ("graphql_entity", "", ", schema_only = true"),
            ("repository_entity", "", ""),
        ] {
            for field_attr in always_rejected_field_attrs {
                let input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attr}
                    #[{entity_attr}(backend = "sqlite", table = "notes", plural = "Notes" {mode})]
                    #[graphql_orm(search(index = true))]
                    struct Note {{
                        #[primary_key]
                        id: String,
                        {field_attr}
                        #[graphql_orm(search_relation(fields = ["label"]))]
                        #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
                        labels: Vec<Label>,
                    }}
                    "#
                ))
                .unwrap();
                let err = generate_graphql_entity(&input).expect_err(&format!(
                    "expected `{field_attr}` with `{entity_attr}{object_attr}{mode}` to fail"
                ));
                assert!(
                    err.to_string().contains("search_relation"),
                    "unexpected error for `{field_attr}`: {err}"
                );
            }

            for struct_attr in [
                "#[graphql(visible = false)]",
                "#[graphql(visible = \"can_view\")]",
                "#[graphql(guard = \"AdminGuard\")]",
            ] {
                for field_attr in ["", "#[graphql(skip)]"] {
                    let input: DeriveInput = syn::parse_str(&format!(
                        r#"
                        {object_attr}
                        {struct_attr}
                        #[{entity_attr}(backend = "sqlite", table = "notes", plural = "Notes" {mode})]
                        #[graphql_orm(search(index = true))]
                        struct Note {{
                            #[primary_key]
                            id: String,
                            {field_attr}
                            #[graphql_orm(search_relation(fields = ["label"]))]
                            #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
                            labels: Vec<Label>,
                        }}
                        "#
                    ))
                    .unwrap();
                    let err = generate_graphql_entity(&input).expect_err(&format!(
                        "expected struct `{struct_attr}` + field `{field_attr}` with `{entity_attr}{object_attr}{mode}` to fail"
                    ));
                    assert!(
                        err.to_string().contains("search_relation"),
                        "unexpected error for struct `{struct_attr}`: {err}"
                    );
                }
            }
        }

        // RepositoryEntity cannot derive GraphQLRelations, so skip/skip_output fail immediately.
        for field_attr in [
            "#[graphql(skip)]",
            "#[graphql(skip = true)]",
            "#[graphql(skip_output)]",
            "#[graphql(skip_output = true)]",
        ] {
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[repository_entity(backend = "sqlite", table = "notes", plural = "Notes")]
                #[graphql_orm(search(index = true))]
                struct Note {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    {field_attr}
                    #[graphql_orm(search_relation(fields = ["label"]))]
                    #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
                    labels: Vec<Label>,
                }}
                "#
            ))
            .unwrap();
            let err = generate_graphql_entity(&input)
                .expect_err("RepositoryEntity skip/skip_output search_relation must fail");
            assert!(err.to_string().contains("search_relation"), "{err}");
        }

        // On #[graphql(complex)] and schema_only = true, skip/skip_output require a
        // compile-time __GOM_EXPOSED_RELATION_FIELDS witness from GraphQLRelations.
        for (object_attr, mode) in [("#[graphql(complex)]", ""), ("", ", schema_only = true")] {
            for field_attr in [
                "#[graphql(skip)]",
                "#[graphql(skip = true)]",
                "#[graphql(skip_output)]",
                "#[graphql(skip_output = true)]",
            ] {
                let input: DeriveInput = syn::parse_str(&format!(
                    r#"
                    {object_attr}
                    #[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes" {mode})]
                    #[graphql_orm(search(index = true))]
                    struct Note {{
                        #[primary_key]
                        id: String,
                        {field_attr}
                        #[graphql_orm(search_relation(fields = ["label"]))]
                        #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
                        labels: Vec<Label>,
                    }}
                    "#
                ))
                .unwrap();
                let tokens = generate_graphql_entity(&input).unwrap().to_string();
                assert!(
                    tokens.contains("__GOM_EXPOSED_RELATION_FIELDS"),
                    "expected compile-time __GOM_EXPOSED_RELATION_FIELDS witness for `{field_attr}` with `{object_attr}{mode}`"
                );
            }
        }

        // Pure #[graphql_policy_object] guard keeps skipped GraphQLRelations search_relation
        // eligible (verified against __GOM_EXPOSED_RELATION_FIELDS) and unskipped delegated
        // relations directly eligible.
        let policy_input: DeriveInput = syn::parse_quote! {
            #[graphql(complex)]
            #[graphql_orm_policy_object]
            #[graphql(guard = "::graphql_orm::graphql::orm::EntityFieldPolicyGuard::<_, ::graphql_orm::graphql::orm::SqliteBackend>::new(self)")]
            #[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
            #[graphql_orm(search(index = true))]
            struct PolicyNote {
                #[primary_key]
                #[sortable]
                id: String,
                #[graphql(skip)]
                #[graphql_orm(search_relation(fields = ["label"]))]
                #[relation(target = "Label", from = "id", to = "note_id", multiple, emit_fk = false)]
                labels: Vec<Label>,
            }
        };
        let policy_tokens = generate_graphql_entity(&policy_input).unwrap().to_string();
        assert!(policy_tokens.contains("__GOM_EXPOSED_RELATION_FIELDS"));
    }

    #[test]
    fn relation_metadata_rejects_struct_and_field_visible_or_guard_on_generated_relations() {
        for (struct_attr, field_attr) in [
            ("#[graphql(complex, visible = false)]", "#[graphql(skip)]"),
            (
                "#[graphql(complex, guard = \"AdminGuard\")]",
                "#[graphql(skip)]",
            ),
            ("#[graphql(complex)]", "#[graphql(skip, visible = false)]"),
            (
                "#[graphql(complex)]",
                "#[graphql(skip, guard = \"AdminGuard\")]",
            ),
            ("#[graphql(complex)]", "#[graphql(skip, inaccessible)]"),
        ] {
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                {struct_attr}
                #[graphql_entity(backend = "sqlite", table = "records", plural = "Records")]
                struct Record {{
                    #[primary_key]
                    #[sortable]
                    id: i64,
                    {field_attr}
                    #[relation(target = "Record", from = "id", to = "id", emit_fk = false)]
                    related: Option<Box<Record>>,
                }}
                "#
            ))
            .unwrap();
            let entity_tokens = generate_graphql_entity(&input).unwrap().to_string();
            let entity_rel = entity_tokens.split("RelationMetadata {").nth(1).unwrap();
            assert!(
                entity_rel
                    .split("is_readable : ")
                    .nth(1)
                    .unwrap()
                    .starts_with("false || (false &&"),
                "entity RelationMetadata must be unreadable for {struct_attr} / {field_attr}: {entity_rel}"
            );
            let rel_tokens = crate::relations::generate_graphql_relations(&input)
                .unwrap()
                .to_string();
            let rel_meta = rel_tokens.split("RelationMetadata {").nth(1).unwrap();
            assert!(
                rel_meta
                    .split("is_readable : ")
                    .nth(1)
                    .unwrap()
                    .starts_with("false &&"),
                "relations RelationMetadata must be unreadable for {struct_attr} / {field_attr}: {rel_meta}"
            );
        }
    }

    #[test]
    fn schema_only_and_full_share_identical_metadata_trait_impls() {
        let make = |extra: &str| {
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(table = "shared_records", plural = "SharedRecords"{extra})]
                struct SharedRecord {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    title: String,
                }}
                "#
            ))
            .unwrap();
            generate_graphql_entity(&input).unwrap().to_string()
        };
        let full = make("");
        let schema_only = make(", schema_only = true");

        for trait_header in [
            "impl :: graphql_orm :: graphql :: orm :: DatabaseEntity for SharedRecord",
            "impl :: graphql_orm :: graphql :: orm :: DatabaseSchema for SharedRecord",
            "impl :: graphql_orm :: graphql :: orm :: EntityRelations for SharedRecord",
            "impl :: graphql_orm :: graphql :: orm :: Entity for SharedRecord",
            "impl :: graphql_orm :: graphql :: orm :: GraphqlSemanticResultTypeMetadata for SharedRecord",
        ] {
            assert!(
                full.contains(trait_header),
                "full output missing `{trait_header}`"
            );
            assert!(
                schema_only.contains(trait_header),
                "schema_only output missing `{trait_header}`"
            );
        }

        // schema_only omits query/filter/row-decode and full-entity-only Entity methods.
        assert!(!schema_only.contains("SharedRecordWhereInput"));
        assert!(!schema_only.contains("FromSqlRow"));
        assert!(!schema_only.contains("fn repository_policy_record"));
        assert!(full.contains("SharedRecordWhereInput"));
        assert!(full.contains("FromSqlRow"));
        assert!(full.contains("fn repository_policy_record"));

        // Dead __gom_rebind_sql helper is no longer emitted on entities.
        assert!(!full.contains("__gom_rebind_sql"));
        assert!(!schema_only.contains("__gom_rebind_sql"));
    }

    #[test]
    fn plain_entity_has_zero_sort_key_overhead() {
        let input: DeriveInput = syn::parse_str(
            r#"
            #[graphql_entity(table = "plain_devices", plural = "PlainDevices", backend = "sqlite")]
            struct PlainDevice {
                #[primary_key]
                #[sortable]
                id: String,
                #[sortable]
                ip_address: Option<String>,
            }
            "#,
        )
        .unwrap();
        let generated = generate_graphql_entity(&input).unwrap().to_string();
        assert!(
            !generated.contains("SortKeyedEntity"),
            "plain entity must not emit SortKeyedEntity: {generated}"
        );
        assert!(
            !generated.contains("__sort"),
            "plain entity must not emit shadow __sort column: {generated}"
        );
        assert!(
            !generated.contains("__gom_has_sort_keys"),
            "plain entity must not emit __gom_has_sort_keys: {generated}"
        );
    }

    #[test]
    fn sort_normalizer_emits_shadow_metadata_and_routes_ordering_across_backends() {
        let lanes: &[(&str, &str, &str)] = &[
            #[cfg(feature = "sqlite")]
            ("sqlite", "DatabaseBackend :: Sqlite", "ip_address__sort"),
            #[cfg(feature = "postgres")]
            (
                "postgres",
                "DatabaseBackend :: Postgres",
                "ip_address__sort",
            ),
            #[cfg(feature = "mssql")]
            ("mssql", "DatabaseBackend :: Mssql", "[ip_address__sort]"),
        ];
        assert!(!lanes.is_empty());

        for &(backend, expected_backend_token, expected_order_col) in lanes {
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(table = "devices", plural = "Devices", backend = "{backend}")]
                struct Device {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    #[sortable]
                    #[backup(redact)]
                    #[graphql_orm(sort_normalizer = graphql_orm::graphql::orm::IpAddrSortNormalizer)]
                    ip_address: Option<String>,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_entity(&input).unwrap().to_string();
            assert!(
                generated.contains(
                    "impl :: graphql_orm :: graphql :: orm :: SortKeyedEntity for Device"
                ),
                "missing SortKeyedEntity for {backend}"
            );
            assert!(
                generated.contains("fn __gom_has_sort_keys () -> bool { true }"),
                "missing __gom_has_sort_keys for {backend}"
            );
            assert!(
                generated.contains(expected_backend_token),
                "missing {expected_backend_token} in __sort_key_sql_type for {backend}"
            );
            // Shadow column is absent from SELECT column_names().
            let col_names_start = generated
                .find("fn column_names")
                .expect("column_names emitted");
            let col_names_end = generated[col_names_start..].find('}').unwrap() + col_names_start;
            let col_names_fn = &generated[col_names_start..col_names_end];
            assert!(
                !col_names_fn.contains("ip_address__sort"),
                "shadow column leaked into column_names for {backend}: {col_names_fn}"
            );
            // GeneratedRelationReadability::COLUMNS lists shadow as unreadable.
            assert!(
                generated.contains("(\"ip_address__sort\" , false)"),
                "missing unreadable shadow entry in GeneratedRelationReadability for {backend}"
            );
            // Backup policy for redact source becomes Exclude on shadow.
            assert!(
                generated.contains("ColumnBackupPolicy :: Exclude"),
                "shadow column must exclude redacted source from backups for {backend}"
            );
            // OrderBy routes to shadow column.
            let order_start = generated
                .find("fn to_sql_order")
                .expect("to_sql_order emitted");
            let order_end = generated[order_start..]
                .find("fn referenced_fields")
                .unwrap()
                + order_start;
            let order_fn = &generated[order_start..order_end];
            assert!(
                order_fn.contains(expected_order_col),
                "to_sql_order must route to {expected_order_col} for {backend}: {order_fn}"
            );
        }
    }

    #[test]
    fn sort_normalizer_sanitizes_schema_qualified_table_in_shadow_index_name() {
        let lanes: &[(&str, &str, &str)] = &[
            #[cfg(feature = "sqlite")]
            ("sqlite", "devices", "idx_devices_ip_address__sort"),
            #[cfg(feature = "postgres")]
            (
                "postgres",
                "app.devices",
                "idx_app_devices_ip_address__sort",
            ),
            #[cfg(feature = "mssql")]
            ("mssql", "dbo.devices", "idx_dbo_devices_ip_address__sort"),
        ];
        assert!(!lanes.is_empty());

        for &(backend, table, expected_index) in lanes {
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(table = "{table}", plural = "Devices", backend = "{backend}")]
                struct Device {{
                    #[primary_key]
                    #[sortable]
                    id: String,
                    #[sortable]
                    #[graphql_orm(sort_normalizer = graphql_orm::graphql::orm::IpAddrSortNormalizer)]
                    ip_address: Option<String>,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_entity(&input).unwrap().to_string();
            let expected_literal = format!("\"{expected_index}\"");
            assert!(
                generated.contains(&expected_literal),
                "expected sanitized shadow index {expected_literal} for {backend} ({table}): {generated}"
            );
            assert!(
                !generated.contains(&format!("\"idx_{table}_ip_address__sort\""))
                    || !table.contains('.'),
                "shadow index must not retain literal dots for {backend} ({table})"
            );
        }
    }

    #[test]
    fn private_and_unreadable_predicate_exposure_separates_repository_from_graphql() {
        use super::super::metadata::PredicateExposure;

        let parse = |field_src: &str| -> syn::Result<super::super::metadata::FieldMetadata> {
            let field: syn::Field =
                syn::parse::Parser::parse_str(syn::Field::parse_named, field_src).unwrap();
            super::super::field_attrs::parse_field_metadata(&field)
        };

        // Issue #215 reproducer: read=false + graphql(skip) + filterable -> RepositoryOnly.
        let meta = parse(
            r#"
            #[graphql(skip)]
            #[graphql_orm(read = false, order = false, subscribe = false)]
            #[filterable(type = "string")]
            source_tag: String
            "#,
        )
        .unwrap();
        assert_eq!(meta.filter_exposure(), PredicateExposure::RepositoryOnly);
        assert_eq!(meta.order_exposure(), PredicateExposure::Disabled);

        // Derive-owned read=false + filterable + sortable -> RepositoryOnly for both.
        let meta = parse(
            r#"
            #[graphql_orm(read = false)]
            #[filterable(type = "string")]
            #[sortable]
            custody_key: String
            "#,
        )
        .unwrap();
        assert_eq!(meta.filter_exposure(), PredicateExposure::RepositoryOnly);
        assert_eq!(meta.order_exposure(), PredicateExposure::RepositoryOnly);

        // Explicit private + filter="repository" / order="repository" -> RepositoryOnly.
        let meta = parse(
            r#"
            #[graphql_orm(private, filter = "repository", order = "repository")]
            #[filterable(type = "string")]
            #[sortable]
            partition: String
            "#,
        )
        .unwrap();
        assert_eq!(meta.filter_exposure(), PredicateExposure::RepositoryOnly);
        assert_eq!(meta.order_exposure(), PredicateExposure::RepositoryOnly);

        // Readable field with explicit filter="repository" / order="repository" -> RepositoryOnly.
        let meta = parse(
            r#"
            #[graphql_orm(filter = "repository", order = "repository")]
            #[filterable(type = "string")]
            #[sortable]
            label: String
            "#,
        )
        .unwrap();
        assert_eq!(meta.filter_exposure(), PredicateExposure::RepositoryOnly);
        assert_eq!(meta.order_exposure(), PredicateExposure::RepositoryOnly);

        // Unreadable field with explicit filter="public" / order="public" -> Public.
        let meta = parse(
            r#"
            #[graphql_orm(read = false, filter = "public", order = "public")]
            #[filterable(type = "string")]
            #[sortable]
            token: String
            "#,
        )
        .unwrap();
        assert_eq!(meta.filter_exposure(), PredicateExposure::Public);
        assert_eq!(meta.order_exposure(), PredicateExposure::Public);

        // Diagnostics: private + public, missing filterable/sortable, invalid values.
        for (src, expected) in [
            (
                r#"#[graphql_orm(private, filter = "public")] #[filterable(type = "string")] x: String"#,
                "private fields cannot declare filter = \"public\"",
            ),
            (
                r#"#[graphql_orm(private, order = "public")] #[sortable] x: String"#,
                "private fields cannot declare order = \"public\"",
            ),
            (
                r#"#[graphql_orm(filter = "repository")] x: String"#,
                "require #[filterable]",
            ),
            (
                r#"#[graphql_orm(order = "repository")] x: String"#,
                "require #[sortable]",
            ),
            (
                r#"#[graphql_orm(filter = "internal")] #[filterable(type = "string")] x: String"#,
                "filter must be a boolean, \"public\", or \"repository\"",
            ),
            (
                r#"#[graphql_orm(order = "internal")] #[sortable] x: String"#,
                "order must be a boolean, \"public\", or \"repository\"",
            ),
        ] {
            let err = parse(src).err().expect("expected parse error");
            assert!(
                err.to_string().contains(expected),
                "expected `{expected}` in `{err}` for `{src}`"
            );
        }

        // Across all enabled backends, repository-only filter/order fields stay absent from
        // GeneratedInputFields::FIELDS while remaining public Rust struct fields.
        for backend in crate::backend::enabled_backends() {
            let backend = backend.name();
            let input: DeriveInput = syn::parse_str(&format!(
                r#"
                #[graphql_entity(backend = "{backend}", table = "records", plural = "Records")]
                struct Record {{
                    #[primary_key]
                    #[filterable(type = "string")]
                    #[sortable]
                    id: String,
                    #[graphql(skip)]
                    #[graphql_orm(read = false, order = false, subscribe = false)]
                    #[filterable(type = "string")]
                    source_tag: String,
                    #[graphql_orm(private, filter = "repository", order = "repository")]
                    #[filterable(type = "string")]
                    #[sortable]
                    private_part: String,
                }}
                "#
            ))
            .unwrap();
            let generated = generate_graphql_entity(&input).unwrap().to_string();
            assert!(generated.contains("pub source_tag :"));
            assert!(generated.contains("pub private_part :"));
            assert!(
                generated.contains("source_tag : :: std :: default :: Default :: default ()"),
                "source_tag must be skipped in GraphQL InputType::parse on {backend}"
            );
            assert!(
                generated.contains("private_part : :: std :: default :: Default :: default ()"),
                "private_part must be skipped in GraphQL InputType::parse on {backend}"
            );
            assert!(
                !generated.contains("InputField { name : \"sourceTag\""),
                "sourceTag must not appear in GraphQL InputFields on {backend}"
            );
            assert!(
                !generated.contains("InputField { name : \"privatePart\""),
                "privatePart must not appear in GraphQL InputFields on {backend}"
            );
        }
    }

    #[test]
    fn predicate_exposure_is_order_independent_for_enum_text_private_and_graphql_skip() {
        use super::super::metadata::PredicateExposure;

        let parse = |field_src: &str| -> syn::Result<super::super::metadata::FieldMetadata> {
            let field: syn::Field =
                syn::parse::Parser::parse_str(syn::Field::parse_named, field_src).unwrap();
            super::super::field_attrs::parse_field_metadata(&field)
        };

        // M1: enum_text + filter = "repository" + #[filterable(type = "enum")] in any order.
        for src in [
            r#"#[graphql_orm(filter = "repository", enum_text)] #[filterable(type = "enum")] status: Stage"#,
            r#"#[graphql_orm(enum_text, filter = "repository")] #[filterable(type = "enum")] status: Stage"#,
            r#"#[filterable(type = "enum")] #[graphql_orm(filter = "repository", enum_text)] status: Stage"#,
        ] {
            let meta =
                parse(src).unwrap_or_else(|err| panic!("unexpected error for `{src}`: {err}"));
            assert_eq!(
                meta.filter_exposure(),
                PredicateExposure::RepositoryOnly,
                "expected RepositoryOnly for `{src}`"
            );
        }

        // L2 & L3: `private` defaults to Disabled and is order-independent with filter/order.
        let bare_private = parse(
            r#"
            #[graphql_orm(private)]
            #[filterable(type = "string")]
            #[sortable]
            secret: String
            "#,
        )
        .unwrap();
        assert_eq!(bare_private.filter_exposure(), PredicateExposure::Disabled);
        assert_eq!(bare_private.order_exposure(), PredicateExposure::Disabled);

        for src in [
            r#"#[graphql_orm(filter = "repository", private)] #[filterable(type = "string")] x: String"#,
            r#"#[graphql_orm(private, filter = "repository")] #[filterable(type = "string")] x: String"#,
            r#"#[graphql_orm(filter = "repository")] #[graphql_orm(private)] #[filterable(type = "string")] x: String"#,
        ] {
            let meta =
                parse(src).unwrap_or_else(|err| panic!("unexpected error for `{src}`: {err}"));
            assert_eq!(
                meta.filter_exposure(),
                PredicateExposure::RepositoryOnly,
                "expected RepositoryOnly for `{src}`"
            );
        }

        for src in [
            r#"#[graphql_orm(order = "repository", private)] #[sortable] x: String"#,
            r#"#[graphql_orm(private, order = "repository")] #[sortable] x: String"#,
            r#"#[graphql_orm(order = "repository")] #[graphql_orm(private)] #[sortable] x: String"#,
        ] {
            let meta =
                parse(src).unwrap_or_else(|err| panic!("unexpected error for `{src}`: {err}"));
            assert_eq!(
                meta.order_exposure(),
                PredicateExposure::RepositoryOnly,
                "expected RepositoryOnly for `{src}`"
            );
        }

        for (src, expected) in [
            (
                r#"#[graphql_orm(filter = "public", private)] #[filterable(type = "string")] x: String"#,
                "private fields cannot declare filter = \"public\"",
            ),
            (
                r#"#[graphql_orm(order = "public", private)] #[sortable] x: String"#,
                "private fields cannot declare order = \"public\"",
            ),
        ] {
            let err = parse(src).err().expect("expected private+public refusal");
            assert!(
                err.to_string().contains(expected),
                "expected `{expected}` in `{err}` for `{src}`"
            );
        }

        // M3: #[graphql(skip)] alone (without read = false) defaults to RepositoryOnly,
        // while #[graphql(skip = false)] stays Public and explicit public opt-in works.
        let skip_only = parse(
            r#"
            #[graphql(skip)]
            #[filterable(type = "string")]
            #[sortable]
            skip_only_tag: String
            "#,
        )
        .unwrap();
        assert_eq!(
            skip_only.filter_exposure(),
            PredicateExposure::RepositoryOnly
        );
        assert_eq!(
            skip_only.order_exposure(),
            PredicateExposure::RepositoryOnly
        );

        let skip_false = parse(
            r#"
            #[graphql(skip = false)]
            #[filterable(type = "string")]
            #[sortable]
            public_tag: String
            "#,
        )
        .unwrap();
        assert_eq!(skip_false.filter_exposure(), PredicateExposure::Public);
        assert_eq!(skip_false.order_exposure(), PredicateExposure::Public);

        let skip_with_public = parse(
            r#"
            #[graphql(skip)]
            #[graphql_orm(filter = "public", order = "public")]
            #[filterable(type = "string")]
            #[sortable]
            explicit_public_tag: String
            "#,
        )
        .unwrap();
        assert_eq!(
            skip_with_public.filter_exposure(),
            PredicateExposure::Public
        );
        assert_eq!(skip_with_public.order_exposure(), PredicateExposure::Public);
    }
}
