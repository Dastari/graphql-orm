//! AI schema module ownership and migration contracts.

#[cfg(feature = "_mssql")]
use graphql_orm::graphql::orm::IndexDirection;
use graphql_orm::graphql::orm::{ColumnBackupPolicy, SchemaModuleCatalog};
use graphql_orm_ai::{AI_SCHEMA_MODULE_VERSION, AI_TABLE_NAMESPACE, AiSchemaModule};

fn normalize_identifier(identifier: &str) -> &str {
    let identifier = identifier.trim();
    identifier
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .or_else(|| {
            identifier
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
        })
        .unwrap_or(identifier)
}

fn normalize_table_name(table_name: &str) -> &str {
    normalize_identifier(table_name.rsplit('.').next().unwrap_or(table_name))
}

#[test]
fn ai_schema_module_owns_only_reserved_namespace_tables() {
    let module = AiSchemaModule;
    let catalog = SchemaModuleCatalog::compose(&[&module]).expect("AI module should validate");

    assert_eq!(catalog.modules().len(), 1);
    // SQLite module fingerprint before enabling same-table companion witnesses.
    #[cfg(feature = "sqlite")]
    assert_eq!(catalog.modules()[0].fingerprint, "8cde270738e0225a");
    assert_eq!(catalog.modules()[0].version, AI_SCHEMA_MODULE_VERSION);
    assert_eq!(AI_SCHEMA_MODULE_VERSION, "0.95.0");
    assert_eq!(catalog.entities().len(), 53);
    // The stored-response ledger keeps its identifiers in backups so a
    // restored deletion debt is not lost.
    let ledger = catalog
        .entities()
        .iter()
        .find(|entity| {
            normalize_table_name(entity.table_name) == "graphql_orm_ai_stored_provider_responses"
        })
        .expect("stored-response ledger should be module-owned");
    assert_eq!(
        ledger
            .fields
            .iter()
            .find(|field| field.name == "provider_response_id")
            .expect("response identifier column")
            .backup_policy,
        ColumnBackupPolicy::Include
    );
    assert!(
        catalog
            .entities()
            .iter()
            .all(|entity| normalize_table_name(entity.table_name).starts_with(AI_TABLE_NAMESPACE))
    );
    let append_only_entities = catalog
        .entities()
        .iter()
        .filter(|entity| {
            matches!(
                normalize_table_name(entity.table_name),
                "graphql_orm_ai_run_attempts"
                    | "graphql_orm_ai_run_attempt_outcomes"
                    | "graphql_orm_ai_run_checkpoints"
                    | "graphql_orm_ai_skill_versions"
                    | "graphql_orm_ai_usage_entries"
                    | "graphql_orm_ai_external_usage_entries"
                    | "graphql_orm_ai_pricing_policies"
                    | "graphql_orm_ai_audit_events"
                    | "graphql_orm_ai_egress_events"
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(append_only_entities.len(), 9);
    assert!(append_only_entities.iter().all(|entity| entity.append_only));
    let retention_entities = catalog
        .entities()
        .iter()
        .filter(|entity| entity.retention_policy.is_some())
        .collect::<Vec<_>>();
    if cfg!(feature = "_mssql") {
        assert!(retention_entities.is_empty());
    } else {
        assert_eq!(retention_entities.len(), 1);
        assert_eq!(
            normalize_table_name(retention_entities[0].table_name),
            "graphql_orm_ai_run_checkpoints"
        );
        assert_eq!(
            retention_entities[0].retention_policy,
            Some("graphql_orm_ai.run_checkpoint.retention_purge")
        );
    }
    assert_eq!(catalog.modules()[0].restore_hooks.len(), 4);

    let schema = catalog.schema_model();
    let native_candidate = schema
        .tables
        .iter()
        .find(|table| {
            normalize_table_name(&table.table_name) == "graphql_orm_ai_native_approval_candidates"
        })
        .expect("protected native approval candidate table should exist");
    assert!(native_candidate.columns.iter().any(|column| {
        column.name == "budget_reservation_id" && column.is_unique && !column.nullable
    }));
    for protected in ["protected_preparation", "protected_control_receipt"] {
        assert!(
            native_candidate
                .columns
                .iter()
                .any(|column| { column.name == protected && column.nullable })
        );
        let metadata = catalog
            .entities()
            .iter()
            .find(|entity| {
                normalize_table_name(entity.table_name)
                    == normalize_table_name(&native_candidate.table_name)
            })
            .unwrap();
        assert_eq!(
            metadata
                .fields
                .iter()
                .find(|field| field.name == protected)
                .unwrap()
                .backup_policy,
            ColumnBackupPolicy::Include
        );
    }
    let tool_call = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_tool_calls")
        .unwrap();
    for column in [
        "execution_provenance",
        "provider_tool_id",
        "provider_tool_fingerprint",
    ] {
        assert!(
            tool_call
                .columns
                .iter()
                .any(|candidate| candidate.name == column && candidate.nullable),
            "graphql_orm_ai_tool_calls should include nullable column {column}"
        );
    }
    let counter = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_budget_counters")
        .expect("budget counter table should exist");
    let budget_policy = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_budget_policies")
        .expect("budget policy table should exist");
    assert!(
        budget_policy
            .columns
            .iter()
            .any(|column| { column.name == "scope_key" && !column.nullable })
    );
    let pricing_policy = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_pricing_policies")
        .expect("pricing policy table should exist");
    assert!(pricing_policy.append_only);
    assert!(pricing_policy.columns.iter().any(|column| {
        column.name == "version_reference" && column.is_unique && !column.nullable
    }));
    for expected in ["scope_key", "provider_kind", "provider_model"] {
        if cfg!(feature = "_mssql") {
            // SQL Server stores plain filterable strings as NVARCHAR(MAX),
            // which cannot be an index key unless a declared index narrows it.
            assert!(
                pricing_policy
                    .columns
                    .iter()
                    .any(|column| column.name == expected && column.sql_type == "NVARCHAR(MAX)"),
                "MSSQL pricing_policy.{expected} should remain NVARCHAR(MAX)"
            );
            assert!(
                !pricing_policy
                    .indexes
                    .iter()
                    .any(|index| index.columns == [expected.to_owned()]),
                "MSSQL cannot generate an index on NVARCHAR(MAX) column pricing_policy.{expected}"
            );
        } else {
            assert!(
                pricing_policy
                    .indexes
                    .iter()
                    .any(|index| { index.columns == [expected.to_owned()] && !index.is_unique })
            );
        }
    }
    if cfg!(feature = "_mssql") {
        // SQL Server stores plain filterable strings as NVARCHAR(MAX),
        // which cannot be an index key.
        assert!(
            budget_policy
                .columns
                .iter()
                .any(|column| column.name == "scope_key" && column.sql_type == "NVARCHAR(MAX)")
        );
        assert!(
            !budget_policy
                .indexes
                .iter()
                .any(|index| index.columns == ["scope_key"])
        );
    } else {
        assert!(
            budget_policy
                .indexes
                .iter()
                .any(|index| { index.columns == ["scope_key"] && !index.is_unique })
        );
    }
    assert!(
        counter.composite_unique_indexes.iter().any(|columns| {
            columns == &["budget_policy_id".to_owned(), "period_key".to_owned()]
        })
    );
    let reservation = schema
        .tables
        .iter()
        .find(|table| {
            normalize_table_name(&table.table_name) == "graphql_orm_ai_budget_reservations"
        })
        .expect("budget reservation table should exist");
    assert!(reservation.composite_unique_indexes.iter().any(|columns| {
        columns
            == &[
                "principal_kind".to_owned(),
                "principal_subject".to_owned(),
                "idempotency_key".to_owned(),
            ]
    }));
    assert!(reservation.indexes.iter().any(|index| {
        index.name == "idx_graphql_orm_ai_budget_reservations_scope_state"
            && index.columns == ["scope_kind", "scope_id", "tenant_id", "state", "expires_at"]
            && !index.is_unique
    }));
    assert!(
        reservation
            .columns
            .iter()
            .any(|column| { column.name == "actual_cached_input_tokens" && column.nullable })
    );
    let inbox_stream = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_inbox_streams")
        .expect("principal inbox stream table should exist");
    assert!(inbox_stream.composite_unique_indexes.iter().any(|columns| {
        columns == &["principal_kind".to_owned(), "principal_subject".to_owned()]
    }));
    let inbox_event = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_inbox_events")
        .expect("principal inbox event table should exist");
    assert!(inbox_event.composite_unique_indexes.iter().any(|columns| {
        columns
            == &[
                "principal_kind".to_owned(),
                "principal_subject".to_owned(),
                "sequence".to_owned(),
            ]
    }));
    let message = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_messages")
        .expect("message table should exist");
    assert!(
        message
            .columns
            .iter()
            .any(|column| { column.name == "protected_preview" && column.nullable })
    );
    assert!(
        message
            .columns
            .iter()
            .any(|column| { column.name == "content_purged_at" && column.nullable })
    );
    assert!(
        message
            .columns
            .iter()
            .any(|column| { column.name == "row_version" && !column.nullable })
    );
    let attachment = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_attachments")
        .expect("attachment table should exist");
    assert!(
        attachment
            .indexes
            .iter()
            .any(|index| { index.columns == ["message_id"] && !index.is_unique })
    );
    let attachment_metadata = catalog
        .entities()
        .iter()
        .find(|entity| normalize_table_name(entity.table_name) == "graphql_orm_ai_attachments")
        .expect("attachment metadata should exist");
    assert_eq!(
        attachment_metadata
            .fields
            .iter()
            .find(|field| field.name == "blob_reference")
            .expect("attachment blob reference should exist")
            .backup_policy,
        ColumnBackupPolicy::Include
    );
    for redacted in ["quarantine_blob_reference", "upload_token_hash"] {
        assert_eq!(
            attachment_metadata
                .fields
                .iter()
                .find(|field| field.name == redacted)
                .expect("redacted attachment field should exist")
                .backup_policy,
            ColumnBackupPolicy::Redact
        );
    }
    let artifact_metadata = catalog
        .entities()
        .iter()
        .find(|entity| {
            normalize_table_name(entity.table_name) == "graphql_orm_ai_attachment_artifacts"
        })
        .expect("attachment artifact metadata should exist");
    assert_eq!(
        artifact_metadata
            .fields
            .iter()
            .find(|field| field.name == "blob_reference")
            .expect("artifact blob reference should exist")
            .backup_policy,
        ColumnBackupPolicy::Include
    );
    assert_eq!(
        artifact_metadata
            .fields
            .iter()
            .find(|field| field.name == "provider_reference")
            .expect("artifact provider reference should exist")
            .backup_policy,
        ColumnBackupPolicy::Redact
    );
    assert!(
        inbox_event
            .columns
            .iter()
            .any(|column| column.name == "scope_key" && !column.nullable)
    );
    let retention = schema
        .tables
        .iter()
        .find(|table| {
            normalize_table_name(&table.table_name) == "graphql_orm_ai_retention_policies"
        })
        .expect("retention policy table should exist");
    assert!(
        retention
            .columns
            .iter()
            .any(|column| { column.name == "scope_key" && column.nullable && !column.is_unique })
    );
    let usage = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_usage_entries")
        .expect("usage table should exist");
    assert!(usage.columns.iter().any(|column| {
        column.name == "budget_reservation_id" && column.is_unique && !column.nullable
    }));
    assert!(
        usage
            .columns
            .iter()
            .any(|column| column.name == "principal_kind" && !column.nullable)
    );
    for defaulted in ["cache_write_input_tokens", "reasoning_output_tokens"] {
        assert!(usage.columns.iter().any(|column| {
            column.name == defaulted && !column.nullable && column.default.is_some()
        }));
    }
    for nullable in [
        "harness_kind",
        "provider_instance_id",
        "cache_savings_microunits",
    ] {
        assert!(
            usage
                .columns
                .iter()
                .any(|column| column.name == nullable && column.nullable)
        );
    }
    assert!(usage.indexes.iter().any(|index| {
        index.name == "idx_graphql_orm_ai_usage_entries_created_id"
            && index.columns == ["created_at", "id"]
            && !index.is_unique
    }));
    // Without the tenant: see the entity. On SQL Server the scope columns are
    // NVARCHAR(MAX) and cannot be index keys, so only SQLite and PostgreSQL
    // declare this index.
    assert_eq!(
        usage.indexes.iter().any(|index| {
            index.name == "idx_graphql_orm_ai_usage_entries_scope_created"
                && index.columns == ["scope_kind", "scope_id", "created_at", "id"]
                && !index.is_unique
        }),
        !cfg!(feature = "_mssql")
    );
    let external_usage = schema
        .tables
        .iter()
        .find(|table| {
            normalize_table_name(&table.table_name) == "graphql_orm_ai_external_usage_entries"
        })
        .expect("external usage table should exist");
    assert!(external_usage.append_only);
    assert!(
        external_usage
            .composite_unique_indexes
            .iter()
            .any(|columns| { columns == &["scope_key".to_owned(), "dedupe_key".to_owned()] })
    );
    assert!(external_usage.indexes.iter().any(|index| {
        index.name == "idx_graphql_orm_ai_external_usage_scope_recorded"
            && index.columns == ["scope_key", "recorded_at", "id"]
            && !index.is_unique
    }));
    let webhook_receipt = schema
        .tables
        .iter()
        .find(|table| {
            normalize_table_name(&table.table_name) == "graphql_orm_ai_provider_webhook_receipts"
        })
        .expect("provider webhook receipt table should exist");
    let webhook_primary_keys = webhook_receipt
        .primary_keys()
        .iter()
        .map(|column| normalize_identifier(column))
        .collect::<Vec<_>>();
    assert_eq!(webhook_primary_keys, ["id", "provider_kind"]);
    assert!(webhook_receipt.indexes.iter().any(|index| {
        index.columns
            == [
                "provider_kind".to_owned(),
                "provider_profile_id".to_owned(),
                "provider_response_id".to_owned(),
                "state".to_owned(),
            ]
            && !index.is_unique
    }));
    for required_column in [
        "receipt_key",
        "provider_profile_id",
        "provider_event_kind",
        "provider_created_at",
    ] {
        assert!(
            webhook_receipt
                .columns
                .iter()
                .any(|column| { column.name == required_column && !column.nullable })
        );
    }
    let background_submission = schema
        .tables
        .iter()
        .find(|table| {
            normalize_table_name(&table.table_name)
                == "graphql_orm_ai_provider_background_submissions"
        })
        .expect("provider background submission table should exist");
    for required_column in [
        "reconciliation_owner",
        "reconciliation_generation",
        "reconciliation_lease_expires_at",
        "reconciliation_next_attempt_at",
        "reconciliation_retry_count",
        "reconciliation_deadline",
        "reconciled_at",
        "retrieval_egress_decision_id",
        "terminal_message_id",
    ] {
        assert!(
            background_submission
                .columns
                .iter()
                .any(|column| column.name == required_column)
        );
    }
    for indexed_column in [
        "reconciliation_lease_expires_at",
        "reconciliation_next_attempt_at",
        "reconciliation_deadline",
    ] {
        assert!(
            background_submission
                .indexes
                .iter()
                .any(|index| index.columns == [indexed_column] && !index.is_unique)
        );
    }
    for defaulted_column in [
        "reconciliation_examine_after",
        "reconciliation_failure_kinds",
    ] {
        assert!(background_submission.columns.iter().any(|column| {
            column.name == defaulted_column
                && !column.nullable
                && column.default.as_deref() == Some("0")
        }));
    }
    // SQL Server has other columns here because `state` is NVARCHAR(MAX) and
    // cannot be an index key: see
    // `sql_server_run_state_has_an_ordered_candidate_index`.
    if !cfg!(feature = "_mssql") {
        for (queue, columns) in [
            (
                "claim",
                &[
                    "state",
                    "reconciliation_examine_after",
                    "reconciliation_next_attempt_at",
                    "created_at",
                    "id",
                    "reconciliation_deadline",
                ][..],
            ),
            (
                "expiry",
                &[
                    "state",
                    "reconciliation_examine_after",
                    "reconciliation_deadline",
                    "created_at",
                    "id",
                ],
            ),
        ] {
            assert!(
                background_submission.indexes.iter().any(|index| {
                    index.name
                        == format!("idx_graphql_orm_ai_provider_background_submissions_{queue}")
                        && index.columns == columns
                        && !index.is_unique
                }),
                "{queue}"
            );
        }
    }
    assert!(
        usage
            .indexes
            .iter()
            .any(|index| { index.columns == ["created_at"] && !index.is_unique })
    );
    for indexed_string_column in [
        "scope_kind",
        "scope_id",
        "tenant_id",
        "principal_kind",
        "principal_subject",
        "provider_kind",
        "provider_model",
    ] {
        if cfg!(feature = "_mssql") {
            // SQL Server keeps these legacy filterable strings as NVARCHAR(MAX)
            // so upgrades stay strictly additive; MAX columns cannot be indexed.
            assert!(
                usage.columns.iter().any(|column| {
                    column.name == indexed_string_column && column.sql_type == "NVARCHAR(MAX)"
                }),
                "MSSQL usage.{indexed_string_column} should remain NVARCHAR(MAX)"
            );
            assert!(
                !usage
                    .indexes
                    .iter()
                    .any(|index| index.columns == [indexed_string_column]),
                "MSSQL cannot generate an index on NVARCHAR(MAX) column usage.{indexed_string_column}"
            );
        } else {
            assert!(
                usage
                    .indexes
                    .iter()
                    .any(|index| { index.columns == [indexed_string_column] && !index.is_unique })
            );
        }
    }
    assert!(
        retention
            .indexes
            .iter()
            .any(|index| { index.is_unique && index.columns == ["scope_key"] })
    );
    assert!(
        retention
            .columns
            .iter()
            .any(|column| { column.name == "inbox_event_retention_seconds" && column.nullable })
    );
    let attempt_outcome = schema
        .tables
        .iter()
        .find(|table| {
            normalize_table_name(&table.table_name) == "graphql_orm_ai_run_attempt_outcomes"
        })
        .expect("run attempt outcome table should exist");
    assert!(
        attempt_outcome
            .columns
            .iter()
            .any(|column| column.name == "attempt_id" && column.is_unique)
    );
    let run = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_runs")
        .expect("run table should exist");
    assert!(
        run.columns
            .iter()
            .any(|column| column.name == "latest_checkpoint_id" && column.nullable)
    );
    let checkpoint = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_run_checkpoints")
        .expect("run checkpoint table should exist");
    assert_eq!(checkpoint.retention_purge, !cfg!(feature = "_mssql"));
    assert!(
        checkpoint
            .columns
            .iter()
            .any(|column| column.name == "protected_state" && column.nullable)
    );
    let session_triage = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_session_triage")
        .expect("session triage table should exist");
    for required_column in [
        "session_id",
        "principal_kind",
        "principal_subject",
        "settled_at",
        "settled_override",
        "unsettled_at",
        "pinned_at",
        "pin_order_key",
        "snoozed_until",
        "last_snooze_wake_at",
        "last_updated_at",
        "row_version",
    ] {
        assert!(
            session_triage
                .columns
                .iter()
                .any(|column| column.name == required_column),
            "missing session triage column {required_column}"
        );
    }
    assert!(session_triage.indexes.iter().any(|index| {
        index.is_unique && index.columns == ["session_id", "principal_kind", "principal_subject"]
    }));
    let session_triage_metadata = catalog
        .entities()
        .iter()
        .find(|entity| normalize_table_name(entity.table_name) == "graphql_orm_ai_session_triage")
        .expect("session triage metadata should exist");
    assert!(
        session_triage_metadata
            .fields
            .iter()
            .all(|field| field.backup_policy == ColumnBackupPolicy::Include)
    );
    let session_visits = schema
        .tables
        .iter()
        .find(|table| normalize_table_name(&table.table_name) == "graphql_orm_ai_session_visits")
        .expect("session visits table should exist");
    for required_column in [
        "session_id",
        "principal_kind",
        "principal_subject",
        "last_visited_at",
        "last_visited_stream_head",
        "marked_unread_at",
        "last_updated_at",
        "row_version",
    ] {
        assert!(
            session_visits
                .columns
                .iter()
                .any(|column| column.name == required_column),
            "missing session visits column {required_column}"
        );
    }
    assert!(session_visits.indexes.iter().any(|index| {
        index.is_unique && index.columns == ["session_id", "principal_kind", "principal_subject"]
    }));
    let session_visits_metadata = catalog
        .entities()
        .iter()
        .find(|entity| normalize_table_name(entity.table_name) == "graphql_orm_ai_session_visits")
        .expect("session visits metadata should exist");
    assert!(
        session_visits_metadata
            .fields
            .iter()
            .all(|field| field.backup_policy == ColumnBackupPolicy::Include)
    );
}

// PostgreSQL's 63-byte limit does not apply to SQL Server identifiers.
#[cfg(not(feature = "_mssql"))]
#[test]
fn ai_schema_identifiers_fit_postgres_identifier_limit() {
    let module = AiSchemaModule;
    let catalog = SchemaModuleCatalog::compose(&[&module]).expect("AI module should validate");
    let schema = catalog.schema_model();
    let mut names = Vec::new();
    for table in &schema.tables {
        names.push(table.table_name.clone());
        names.extend(table.columns.iter().map(|column| column.name.clone()));
        names.extend(table.indexes.iter().map(|index| index.name.to_owned()));
        names.extend(
            table
                .check_constraints
                .iter()
                .map(|check| check.name.to_string()),
        );
        names.extend(table.search_indexes.iter().map(|index| index.name.clone()));
        names.extend(
            table
                .foreign_keys
                .iter()
                .filter_map(|foreign_key| foreign_key.constraint_name.clone()),
        );
    }
    let too_long = names
        .into_iter()
        .filter(|name| name.len() > 63)
        .collect::<Vec<_>>();
    assert!(
        too_long.is_empty(),
        "identifiers over 63 bytes: {too_long:?}"
    );
    let receipts = schema
        .tables
        .iter()
        .find(|table| table.table_name == "graphql_orm_ai_provider_webhook_receipts")
        .expect("webhook receipts table");
    assert!(receipts.indexes.iter().any(|index| {
        index
            .name
            .starts_with("idx_graphql_orm_ai_provider_webhook_receipts_p_")
            && index.name.len() == 63
    }));
}

/// Schema module 0.82.0 adds three unique indexes. A store at 0.81.0 whose rows
/// already repeat one of those keys is refused with a typed error before any
/// migration statement runs, and upgrades once the repeated row is resolved.
#[cfg(feature = "sqlite")]
mod unique_constraint_upgrade {
    use graphql_orm::graphql::orm::{
        ApplyOptions, MigrationStep, OrmSchemaModule, SchemaModuleCatalog, UniqueIndexDuplicates,
    };
    use graphql_orm::prelude::{Database, SqliteBackend};
    use graphql_orm::uuid::Uuid;
    use graphql_orm_ai::AiSchemaModule;

    const CHECKPOINTS: &str = "graphql_orm_ai_context_checkpoints";

    /// The added unique indexes, as (table, key columns).
    const ADDED: [(&str, &[&str]); 3] = [
        ("graphql_orm_ai_approvals", &["tool_call_id"]),
        (
            "graphql_orm_ai_run_attempts",
            &["run_id", "lease_generation"],
        ),
        (CHECKPOINTS, &["session_id", "through_sequence"]),
    ];

    fn added_index_names() -> Vec<String> {
        let module = AiSchemaModule;
        let catalog = SchemaModuleCatalog::compose(&[&module]).expect("AI module should compose");
        let model = catalog.schema_model();
        ADDED
            .iter()
            .map(|(table, columns)| {
                model
                    .tables
                    .iter()
                    .find(|candidate| candidate.table_name == *table)
                    .and_then(|table| {
                        table
                            .indexes
                            .iter()
                            .find(|index| index.is_unique && index.columns == *columns)
                    })
                    .map(|index| index.name.to_owned())
                    .unwrap_or_else(|| panic!("{table} should declare a unique index"))
            })
            .collect()
    }

    async fn existing_indexes(database: &Database<SqliteBackend>, names: &[String]) -> Vec<String> {
        let mut found = Vec::new();
        for name in names {
            let present = graphql_orm::sqlx::query_as::<_, (i64,)>(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?",
            )
            .bind(name)
            .fetch_one(database.pool())
            .await
            .expect("index catalogue should read")
            .0;
            if present == 1 {
                found.push(name.clone());
            }
        }
        found
    }

    async fn insert_checkpoint(
        database: &Database<SqliteBackend>,
        session_id: Uuid,
        through_sequence: i64,
    ) -> Result<String, graphql_orm::sqlx::Error> {
        let id = Uuid::new_v4().to_string();
        graphql_orm::sqlx::query(&format!(
            "INSERT INTO {CHECKPOINTS} (id, session_id, through_sequence, source_hash, \
             token_estimate, provider_kind, provider_model, protected_summary) \
             VALUES (?, ?, ?, 'source', 1, 'mock', 'upgrade-test', '{{}}')"
        ))
        .bind(&id)
        .bind(session_id.to_string())
        .bind(through_sequence)
        .execute(database.pool())
        .await
        .map(|_| id)
    }

    #[tokio::test]
    async fn upgrade_refuses_existing_duplicate_keys_before_any_ddl_then_applies_once_clean() {
        let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        let module = AiSchemaModule;
        let initial = database
            .schema()
            .plan_migration_to_entities("ai-unique-v1", "AI module", module.entities())
            .await
            .expect("AI module should plan");
        database
            .schema()
            .apply_migration(&initial, ApplyOptions::default())
            .await
            .expect("AI module should apply");

        // Reproduce a schema module 0.81.0 store: the three indexes are absent
        // and one of the keys already repeats.
        let names = added_index_names();
        for name in &names {
            graphql_orm::sqlx::query(&format!("DROP INDEX \"{name}\""))
                .execute(database.pool())
                .await
                .expect("added unique index should drop");
        }
        let session_id = Uuid::new_v4();
        insert_checkpoint(&database, session_id, 7)
            .await
            .expect("first checkpoint should insert");
        let duplicate = insert_checkpoint(&database, session_id, 7)
            .await
            .expect("a 0.81.0 store accepts the repeated key");
        insert_checkpoint(&database, session_id, 8)
            .await
            .expect("a distinct key should insert");

        let upgrade = database
            .schema()
            .plan_migration_to_entities("ai-unique-v2", "unique indexes", module.entities())
            .await
            .expect("upgrade should plan");
        assert_eq!(upgrade.steps.len(), 3, "{:?}", upgrade.statements);
        for (table, columns) in ADDED {
            assert!(upgrade.steps.iter().any(|step| matches!(
                &step.step,
                MigrationStep::CreateIndex { table_name, index }
                    if table_name == table && index.is_unique && index.columns == columns
            )));
        }

        let refused = database
            .schema()
            .apply_migration(&upgrade, ApplyOptions::default())
            .await
            .expect_err("repeated keys must refuse the upgrade");
        let duplicates = UniqueIndexDuplicates::from_error(&refused)
            .unwrap_or_else(|| panic!("refusal should be typed: {refused:?}"));
        assert_eq!(duplicates.table, CHECKPOINTS);
        assert_eq!(duplicates.columns, ["session_id", "through_sequence"]);
        assert!(names.contains(&duplicates.index));
        // Nothing ran: no index was created, including those on clean tables,
        // and the version was not recorded.
        assert_eq!(
            existing_indexes(&database, &names).await,
            Vec::<String>::new()
        );
        assert_eq!(
            database
                .schema()
                .current_version()
                .await
                .expect("version should read"),
            Some("ai-unique-v1".to_owned())
        );

        // The host resolves the duplicate and applies the same plan.
        let removed = graphql_orm::sqlx::query(&format!("DELETE FROM {CHECKPOINTS} WHERE id = ?"))
            .bind(&duplicate)
            .execute(database.pool())
            .await
            .expect("duplicate checkpoint should delete")
            .rows_affected();
        assert_eq!(removed, 1);
        database
            .schema()
            .apply_migration(&upgrade, ApplyOptions::default())
            .await
            .expect("a clean store should upgrade");
        let mut created = existing_indexes(&database, &names).await;
        created.sort();
        let mut expected = names.clone();
        expected.sort();
        assert_eq!(created, expected);
        assert!(
            database
                .schema()
                .plan_migration_to_entities("ai-unique-v3", "replan", module.entities())
                .await
                .expect("replan should succeed")
                .steps
                .is_empty()
        );

        // The constraint now holds for new rows.
        assert!(insert_checkpoint(&database, session_id, 7).await.is_err());
        insert_checkpoint(&database, session_id, 9)
            .await
            .expect("a new key should insert");
    }
}

#[cfg(feature = "_mssql")]
#[test]
fn sql_server_run_state_has_an_ordered_candidate_index() {
    let catalog = SchemaModuleCatalog::compose(&[&AiSchemaModule]).unwrap();
    let schema = catalog.schema_model();
    let runs = schema
        .tables
        .iter()
        .find(|table| table.table_name == "[graphql_orm_ai_runs]")
        .unwrap();
    for (timestamp, created_at) in [("lease_expires_at", false), ("next_attempt_at", true)] {
        let mut columns = vec!["state", timestamp, "recovery_examined_at"];
        if created_at {
            columns.push("created_at");
        }
        columns.push("id");
        assert!(runs.indexes.iter().any(|index| index.columns == columns));
    }
    assert!(runs.columns.iter().any(|column| {
        column.name == "state" && column.sql_type == "NVARCHAR(450) COLLATE Latin1_General_100_BIN2"
    }));

    let usage = schema
        .tables
        .iter()
        .find(|table| table.table_name == "[graphql_orm_ai_usage_entries]")
        .expect("MSSQL usage entries table");
    for legacy_string_col in ["scope_kind", "scope_id", "tenant_id"] {
        assert!(
            usage.columns.iter().any(|column| {
                column.name == legacy_string_col && column.sql_type == "NVARCHAR(MAX)"
            }),
            "MSSQL {legacy_string_col} must stay NVARCHAR(MAX) so 0.88.0 -> 0.90.0 is strictly additive"
        );
        assert!(
            !usage
                .indexes
                .iter()
                .any(|index| index.columns.contains(&legacy_string_col)),
            "MSSQL cannot index NVARCHAR(MAX) {legacy_string_col}"
        );
    }
    assert!(usage.indexes.iter().any(|index| {
        index.name == "idx_graphql_orm_ai_usage_entries_created_id"
            && index.columns == ["created_at", "id"]
            && !index.is_unique
    }));

    // The state cannot be an index key here, so the queue indexes start with
    // `reconciled_at` and hold every column that the queue scans compare.
    let submissions = schema
        .tables
        .iter()
        .find(|table| table.table_name == "[graphql_orm_ai_provider_background_submissions]")
        .expect("MSSQL background submissions table");
    for (name, columns, filter) in [
        (
            "idx_graphql_orm_ai_provider_background_submissions_claim",
            &[
                "reconciled_at",
                "reconciliation_examine_after",
                "reconciliation_next_attempt_at",
                "created_at",
                "id",
                "reconciliation_deadline",
            ][..],
            None,
        ),
        (
            "idx_graphql_orm_ai_provider_background_submissions_expiry",
            &[
                "reconciled_at",
                "reconciliation_examine_after",
                "reconciliation_deadline",
                "created_at",
                "id",
                "reconciliation_next_attempt_at",
            ],
            Some("reconciliation_next_attempt_at"),
        ),
        (
            "idx_graphql_orm_ai_provider_background_submiss_0586a31d24b4c53c",
            &["reconciliation_examine_after"],
            None,
        ),
        (
            "idx_graphql_orm_ai_provider_background_submiss_f7daba86b0168cb8",
            &["reconciled_at"],
            None,
        ),
    ] {
        let index = submissions
            .indexes
            .iter()
            .find(|index| index.name == name)
            .unwrap_or_else(|| panic!("{name} should exist"));
        assert_eq!(index.columns, columns, "{name}");
        assert!(!index.is_unique && index.included_columns.is_empty());
        assert!(
            index
                .column_directions
                .iter()
                .all(|direction| *direction == IndexDirection::Asc),
            "{name}"
        );
        // A column without values means `IS NOT NULL`.
        assert_eq!(
            index
                .predicate
                .as_ref()
                .map(|predicate| (predicate.column, predicate.values.len())),
            filter.map(|column| (column, 0)),
            "{name}"
        );
    }
}

#[cfg(feature = "sqlite")]
#[path = "support/legacy_approval_upgrade.rs"]
mod legacy_approval_upgrade;

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_upgrades_legacy_approval_lookup_index() {
    let database = graphql_orm::prelude::Database::<graphql_orm_ai::AiOrmBackend>::connect_sqlite(
        "sqlite::memory:",
    )
    .await
    .expect("open SQLite fixture");
    legacy_approval_upgrade::legacy_approval_upgrade(&database).await;
}

/// Schema module 0.89.0 adds the nullable provider-facing identity of a
/// broker-routed tool call (on top of the 0.88.0 session-triage tables). A
/// 0.88.0 store upgrades to 0.89.0 with two additive column steps and keeps
/// every existing row as a direct call: both columns null.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn tool_call_provider_identity_upgrade_is_additive_and_keeps_rows_direct() {
    use graphql_orm::graphql::orm::{ApplyOptions, MigrationRisk, MigrationStep, OrmSchemaModule};
    use graphql_orm::prelude::{Database, SqliteBackend};

    const TOOL_CALLS: &str = "graphql_orm_ai_tool_calls";
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = AiSchemaModule;
    let initial = database
        .schema()
        .plan_migration_to_entities("ai-provider-identity-v1", "AI module", module.entities())
        .await
        .expect("AI module should plan");
    database
        .schema()
        .apply_migration(&initial, ApplyOptions::default())
        .await
        .expect("AI module should apply");
    // Reproduce a 0.88.0 store with one direct call.
    for column in ["provider_tool_id", "provider_tool_fingerprint"] {
        graphql_orm::sqlx::query(&format!("ALTER TABLE {TOOL_CALLS} DROP COLUMN {column}"))
            .execute(database.pool())
            .await
            .expect("0.89.0 column should drop");
    }
    let id = graphql_orm::uuid::Uuid::new_v4().to_string();
    graphql_orm::sqlx::query(&format!(
        "INSERT INTO {TOOL_CALLS} (id, run_id, provider_call_key, provider_call_id, \
         provider_turn_index, tool_call_index, tool_id, tool_fingerprint, argument_hash, risk, \
         lease_generation, state, created_at, row_version) \
         VALUES (?, ?, 'legacy-key', 'legacy-call', 0, 0, 'records.update', 'fingerprint', \
         'arguments', 'high_impact', 1, 'waiting_approval', 1, 0)"
    ))
    .bind(&id)
    .bind(graphql_orm::uuid::Uuid::new_v4().to_string())
    .execute(database.pool())
    .await
    .expect("a 0.88.0 store accepts a direct call");

    let upgrade = database
        .schema()
        .plan_migration_to_entities(
            "ai-provider-identity-v2",
            "provider identity",
            module.entities(),
        )
        .await
        .expect("upgrade should plan");
    assert_eq!(upgrade.steps.len(), 2, "{:?}", upgrade.statements);
    for column in ["provider_tool_id", "provider_tool_fingerprint"] {
        assert!(
            upgrade
                .steps
                .iter()
                .any(|step| step.risk != MigrationRisk::Destructive
                    && matches!(
                        &step.step,
                        MigrationStep::AddColumn { table_name, column: added }
                            if table_name == TOOL_CALLS && added.name == column && added.nullable
                    ))
        );
    }
    database
        .schema()
        .apply_migration(&upgrade, ApplyOptions::default())
        .await
        .expect("additive upgrade should apply");
    let (provider_tool_id, provider_tool_fingerprint, tool_id) = graphql_orm::sqlx::query_as::<
        _,
        (Option<String>, Option<String>, String),
    >(&format!(
        "SELECT provider_tool_id, provider_tool_fingerprint, tool_id FROM {TOOL_CALLS} WHERE id = ?"
    ))
    .bind(&id)
    .fetch_one(database.pool())
    .await
    .expect("the legacy call should read");
    assert_eq!((provider_tool_id, provider_tool_fingerprint), (None, None));
    assert_eq!(tool_id, "records.update");
}

/// Schema module 0.89.0 carries the persisted `"failed"` subscription wait
/// adoption state, which has no physical DDL of its own. Its advertised module
/// version and fingerprint must differ from 0.86.0 so older 0.86.0 restore code
/// rejects 0.89.0 backups by module version/fingerprint instead of treating
/// `"failed"` as an unknown state value, while `protected_outcome` stays
/// backup-redacted.
#[test]
fn schema_module_0_89_0_advertises_new_version_and_refuses_downgrade_by_fingerprint() {
    use graphql_orm::graphql::orm::{
        EntityMetadata, OrmSchemaModule, SchemaModuleDescriptor, SchemaModuleRestoreHook,
    };
    use graphql_orm_ai::{AI_SCHEMA_MODULE_ID, AiRestoreReconciler, AiRestoreSnapshotFacts};

    struct LegacyAiSchemaModule086;

    static LEGACY_DESCRIPTOR: SchemaModuleDescriptor =
        SchemaModuleDescriptor::new(AI_SCHEMA_MODULE_ID, "0.86.0", AI_TABLE_NAMESPACE);

    impl OrmSchemaModule for LegacyAiSchemaModule086 {
        fn descriptor(&self) -> &SchemaModuleDescriptor {
            &LEGACY_DESCRIPTOR
        }

        fn entities(&self) -> &[&'static EntityMetadata] {
            AiSchemaModule.entities()
        }

        fn restore_hooks(&self) -> &[SchemaModuleRestoreHook] {
            AiSchemaModule.restore_hooks()
        }
    }

    let current_catalog =
        SchemaModuleCatalog::compose(&[&AiSchemaModule]).expect("0.89.0 AI module should compose");
    let legacy_catalog = SchemaModuleCatalog::compose(&[&LegacyAiSchemaModule086])
        .expect("0.86.0 AI module should compose");
    let current = &current_catalog.modules()[0];
    let legacy = &legacy_catalog.modules()[0];

    assert_eq!(current.version, "0.95.0");
    assert_eq!(legacy.version, "0.86.0");
    assert_ne!(
        current.fingerprint, legacy.fingerprint,
        "bumping AI_SCHEMA_MODULE_VERSION must change the backup module fingerprint"
    );

    let adoption_entity = current_catalog
        .entities()
        .iter()
        .find(|entity| {
            normalize_table_name(entity.table_name) == "graphql_orm_ai_subscription_wait_adoptions"
        })
        .expect("adoption entity must be module-owned");
    assert_eq!(
        adoption_entity
            .fields
            .iter()
            .find(|field| field.name == "protected_outcome")
            .expect("protected_outcome column")
            .backup_policy,
        ColumnBackupPolicy::Redact
    );

    // An older 0.86.0 reconciler refuses a 0.89.0 backup snapshot by module
    // fingerprint mismatch.
    let legacy_reconciler = AiRestoreReconciler::new(legacy.fingerprint.clone());
    let plan = legacy_reconciler.plan(&AiRestoreSnapshotFacts {
        module_fingerprint: current.fingerprint.clone(),
        missing_key_versions: Vec::new(),
        runs: Vec::new(),
        pending_approval_count: 0,
        pending_egress_consent_count: 0,
        invalid_attachment_metadata_count: 0,
        invalid_attachment_object_count: 0,
        invalid_usage_fact_count: 0,
        invalid_budget_policy_count: 0,
        invalid_pricing_policy_count: 0,
        invalid_skill_catalog_count: 0,
        invalid_rule_policy_count: 0,
        invalid_coordinator_checkpoint_count: 0,
        invalid_context_checkpoint_count: 0,
        invalid_provider_webhook_receipt_count: 0,
        invalid_provider_background_submission_count: 0,
        invalid_provider_session_binding_count: 0,
        invalid_ui_intent_event_count: 0,
        invalid_session_retention_count: 0,
        duplicate_stream_sequence_count: 0,
        stream_gap_count: 0,
    });
    assert!(
        plan.issues
            .iter()
            .any(|issue| issue.code == "AI_RESTORE_SCHEMA_FINGERPRINT_MISMATCH"),
        "0.86.0 reconciler must refuse 0.89.0 backup by fingerprint: {:?}",
        plan.issues
    );
}
