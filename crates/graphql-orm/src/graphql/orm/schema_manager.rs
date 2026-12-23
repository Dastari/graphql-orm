use super::core::{
    AppliedMigrationReport, AppliedSchemaUpgrade, ApplyOptions, EntityMetadata,
    MigrationApplicationMetadata, MigrationRisk, OpaqueIndexReplacements, PlanOptions,
    PlanSettings, PlannedMigration, PlannedMigrationStep, PlannedSchemaTarget,
    PlannedSchemaUpgrade, SchemaAbi, SchemaDiagnostic, SchemaDiagnosticKind,
    SchemaDiagnosticSeverity, SchemaModel, SchemaPolicy, SchemaTarget,
    SchemaTargetValidationReport, SchemaValidationReport, SqliteRetentionContext,
};
use super::execution::{
    applied_migration_records, applied_version_set, ensure_managed_policy, ensure_planning_policy,
};
use super::migrations::{
    classify_migration_steps_for_backend, opaque_index_mismatch_message, schema_after_stage,
    sqlite_retention_context, try_build_migration_plan_with_settings,
    validate_migration_step_capabilities,
};
use super::owned_schema::{SchemaRef, StepRef};
use super::rls::build_schema_target_rls_plan;
#[cfg(feature = "postgres")]
use super::rls::{
    LiveRlsTarget, rls_table_probes, validate_change_journal, validate_protected_rls_tables,
    validate_rls_enforcement_state, validate_rls_models,
};
use super::{IntrospectionBackend, MigrationBackend, OrmBackend, RlsIntrospectionBackend};
use crate::db::Database;

/// Explicit schema validation, planning, and migration API for a [`Database`].
///
/// A `SchemaManager` is created with [`Database::schema`](crate::db::Database::schema).
/// Its methods honor the database's [`SchemaPolicy`]. Validation never mutates
/// the database; migration application requires a backend implementing
/// [`MigrationBackend`].
pub struct SchemaManager<'db, B: OrmBackend> {
    pub(super) database: &'db Database<B>,
}

impl<'db, B: OrmBackend> SchemaManager<'db, B> {
    pub(crate) fn new(database: &'db Database<B>) -> Self {
        Self { database }
    }

    /// Return the schema policy currently attached to the database handle.
    pub fn policy(&self) -> SchemaPolicy {
        self.database.schema_policy()
    }

    /// Validate an already-built schema model against a target model.
    ///
    /// This is a pure in-memory comparison and does not introspect or mutate a
    /// live database.
    pub fn validate(
        &self,
        current: &SchemaModel,
        target: &SchemaModel,
    ) -> crate::Result<SchemaValidationReport> {
        if !self.policy().allows_validation() {
            return Err(sqlx::Error::Protocol(format!(
                "graphql-orm schema policy {} does not allow schema validation",
                self.policy()
            )));
        }

        Ok(validate_schema_models(
            B::DIALECT.name(),
            self.policy(),
            current,
            target,
        ))
    }

    /// Introspect the live database and compare it to metadata from generated entities.
    ///
    /// On SQL Server this fails with an error carrying
    /// [`RestoreInProgress`](super::RestoreInProgress) while a host-run
    /// restore's marker is present; see
    /// [`Database::ensure_no_restore_in_progress`](crate::db::Database::ensure_no_restore_in_progress).
    pub async fn validate_against_entities(
        &self,
        entities: &[&'static EntityMetadata],
    ) -> crate::Result<SchemaValidationReport>
    where
        B: IntrospectionBackend,
    {
        // A partly restored database must not pass a start-up validation.
        self.database
            .check_restore_state_for_schema_validation()
            .await?;
        super::core::validate_static_entity_relations(entities)?;
        let target = SchemaModel::from_entities(entities);
        let current =
            B::introspect_schema_including(self.database.pool(), &declared_tables([&target]))
                .await?;
        self.validate(&current, &target)
    }

    /// Introspect the live database and validate it against a full schema target,
    /// including Postgres RLS metadata when the schema policy manages or validates it.
    ///
    /// For a target with RLS entities on PostgreSQL, the report also contains
    /// [`SchemaDiagnosticSeverity::Error`] diagnostics when RLS would not be
    /// enforced for this database handle's connection role (see
    /// [`Self::validate_rls_enforcement`]), and drift diagnostics for the
    /// search document tables of RLS entities and for the change journal.
    /// With the `change-journal` feature it also reports drift in the
    /// journal's database-side recorder on PostgreSQL: a missing or altered
    /// recorder function or trigger on any single-key table in the target.
    /// Run it with the runtime pool: the role being checked is the one the
    /// pool connects as.
    ///
    /// RLS policy expressions are compared in the form PostgreSQL renders
    /// them: with `search_path` pinned to `pg_catalog, pg_temp`, the declared
    /// predicate and the live expression are each parsed against the table in
    /// a temporary view, inside a transaction that is rolled back. Custom
    /// predicates must schema-qualify names outside `pg_catalog`. Any other policy on an RLS or search document table, and
    /// a policy whose command, `PERMISSIVE` mode or roles differ, is an error,
    /// as is an expression PostgreSQL could not render. Rendering needs the
    /// `TEMP` privilege, which PostgreSQL grants to `PUBLIC` by default.
    ///
    /// On SQL Server this fails with an error carrying
    /// [`RestoreInProgress`](super::RestoreInProgress) while a host-run
    /// restore's marker is present.
    pub async fn validate_target(
        &self,
        target: &SchemaTarget,
    ) -> crate::Result<SchemaTargetValidationReport>
    where
        B: IntrospectionBackend + RlsIntrospectionBackend,
    {
        // A partly restored database must not pass a start-up validation.
        self.database
            .check_restore_state_for_schema_validation()
            .await?;
        let current = B::introspect_schema_including(
            self.database.pool(),
            &declared_tables([&target.schema]),
        )
        .await?;
        let schema = self.validate(&current, &target.schema)?;
        #[cfg(feature = "postgres")]
        let rls_diagnostics = {
            let live = if target.rls.entities.is_empty() && !cfg!(feature = "change-journal") {
                None
            } else {
                B::introspect_rls_enforcement(self.database.pool()).await?
            };
            let probed = if target.rls.entities.is_empty() {
                LiveRlsTarget::default()
            } else {
                let mut probes = rls_table_probes(target);
                // External policies validate enforcement only.
                if matches!(
                    self.policy(),
                    SchemaPolicy::ExternalReadOnly | SchemaPolicy::ExternalWritable
                ) {
                    probes.iter_mut().for_each(|probe| probe.render = false);
                }
                B::introspect_rls_target(self.database.pool(), &probes).await?
            };
            let mut rls_diagnostics = if matches!(
                self.policy(),
                SchemaPolicy::ExternalReadOnly | SchemaPolicy::ExternalWritable
            ) {
                Vec::new()
            } else {
                let mut diagnostics =
                    validate_rls_models(B::DIALECT, self.policy(), &probed, &target.rls);
                diagnostics.extend(validate_protected_rls_tables(
                    B::DIALECT,
                    self.policy(),
                    &probed,
                    live.as_ref(),
                    target,
                ));
                diagnostics.extend(validate_change_journal(
                    B::DIALECT,
                    self.policy(),
                    live.as_ref(),
                    target,
                ));
                diagnostics
            };
            if let Some(live) = &live {
                rls_diagnostics.extend(validate_rls_enforcement_state(
                    B::DIALECT,
                    live,
                    &probed,
                    target,
                ));
            }
            rls_diagnostics
        };
        #[cfg(not(feature = "postgres"))]
        let rls_diagnostics = Vec::new();
        Ok(SchemaTargetValidationReport {
            backend: B::DIALECT.name(),
            policy: self.policy(),
            schema,
            rls_diagnostics,
        })
    }

    /// Check that PostgreSQL enforces the target's RLS for this handle's
    /// connection role, without validating the rest of the schema.
    ///
    /// Call this at service start with the runtime pool and refuse to serve
    /// on any [`SchemaDiagnosticSeverity::Error`]. PostgreSQL skips every
    /// policy for a superuser or `BYPASSRLS` role and for the owner of a table
    /// without `FORCE ROW LEVEL SECURITY`; each case is reported here. The
    /// check covers RLS entity tables, their search document tables and the
    /// change journal, applies under every [`SchemaPolicy`], and returns no
    /// diagnostics for targets without RLS entities or non-PostgreSQL backends.
    pub async fn validate_rls_enforcement(
        &self,
        target: &SchemaTarget,
    ) -> crate::Result<Vec<SchemaDiagnostic>>
    where
        B: RlsIntrospectionBackend,
    {
        #[cfg(feature = "postgres")]
        {
            if target.rls.entities.is_empty() {
                return Ok(Vec::new());
            }
            let Some(live) = B::introspect_rls_enforcement(self.database.pool()).await? else {
                return Ok(Vec::new());
            };
            // Only table resolution and enforcement are read; no expression is
            // rendered.
            let mut probes = rls_table_probes(target);
            probes.iter_mut().for_each(|probe| probe.render = false);
            let probed = B::introspect_rls_target(self.database.pool(), &probes).await?;
            Ok(validate_rls_enforcement_state(
                B::DIALECT,
                &live,
                &probed,
                target,
            ))
        }
        #[cfg(not(feature = "postgres"))]
        {
            let _ = target;
            Ok(Vec::new())
        }
    }

    /// Build a structured migration plan from one schema model to another.
    pub fn plan_migration(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        current: &SchemaModel,
        target: &SchemaModel,
    ) -> crate::Result<PlannedMigration> {
        self.plan_migration_with_options(
            version,
            description,
            current,
            target,
            PlanOptions::default(),
        )
    }

    /// Build a structured migration plan with explicit planning options.
    pub fn plan_migration_with_options(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        current: &SchemaModel,
        target: &SchemaModel,
        options: PlanOptions,
    ) -> crate::Result<PlannedMigration> {
        self.plan_migration_with_options_and_replacements(
            version,
            description,
            current,
            target,
            options,
            PlanSettings::default_replacements(),
        )
    }

    /// Build a structured migration plan with explicit planning options and a
    /// scoped allowlist of reviewed opaque catalog indexes that may be
    /// replaced with `DropIndex` + `CreateIndex`.
    pub fn plan_migration_with_options_and_replacements(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        current: &SchemaModel,
        target: &SchemaModel,
        options: PlanOptions,
        replacements: &OpaqueIndexReplacements,
    ) -> crate::Result<PlannedMigration> {
        self.plan_migration_with_settings(
            version.into(),
            description.into(),
            current,
            target,
            PlanSettings::new(options, replacements).with_sqlite_retention_context(
                // The complete source schema, before unmanaged tables are left out.
                retention_context_after(SqliteRetentionContext::Absent, current),
            ),
        )
    }

    fn plan_migration_with_settings(
        &self,
        version: String,
        description: String,
        current: &SchemaModel,
        target: &SchemaModel,
        settings: PlanSettings<'_>,
    ) -> crate::Result<PlannedMigration> {
        ensure_planning_policy(self.policy(), "plan schema migration")?;
        target.validate_physical_contract()?;
        let planned_current = schema_current_for_plan(current, target, settings.options);
        plan_migration_for_backend::<B>(
            version,
            description,
            Some(current.stable_hash()),
            target.stable_hash(),
            &planned_current,
            target,
            settings,
        )
    }

    /// Introspect the live database and plan a migration to generated entity metadata.
    pub async fn plan_migration_to_entities(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        entities: &[&'static EntityMetadata],
    ) -> crate::Result<PlannedMigration>
    where
        B: IntrospectionBackend,
    {
        self.plan_migration_to_entities_with_options(
            version,
            description,
            entities,
            PlanOptions::default(),
        )
        .await
    }

    /// Introspect the live database and plan a migration to generated entity
    /// metadata using explicit planning options.
    pub async fn plan_migration_to_entities_with_options(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        entities: &[&'static EntityMetadata],
        options: PlanOptions,
    ) -> crate::Result<PlannedMigration>
    where
        B: IntrospectionBackend,
    {
        self.plan_migration_to_entities_with_replacements(
            version,
            description,
            entities,
            options,
            PlanSettings::default_replacements(),
        )
        .await
    }

    /// Introspect the live database and plan a migration to generated entity
    /// metadata using explicit planning options and a scoped allowlist of
    /// reviewed opaque catalog indexes that may be replaced.
    pub async fn plan_migration_to_entities_with_replacements(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        entities: &[&'static EntityMetadata],
        options: PlanOptions,
        replacements: &OpaqueIndexReplacements,
    ) -> crate::Result<PlannedMigration>
    where
        B: IntrospectionBackend,
    {
        super::core::validate_static_entity_relations(entities)?;
        let target = SchemaModel::from_entities(entities);
        let current =
            B::introspect_schema_including(self.database.pool(), &declared_tables([&target]))
                .await?;
        let retention_context = sqlite_retention_context::<B>(
            self.database.pool(),
            creates_purge_table(&current, &target),
        )
        .await?;
        let plan = self.plan_migration_with_settings(
            version.into(),
            description.into(),
            &current,
            &target,
            PlanSettings::new(options, replacements)
                .with_sqlite_retention_context(retention_context),
        )?;
        refuse_taken_search_helpers::<B>(self.database.pool(), &plan).await?;
        Ok(plan)
    }

    /// Introspect the live database and plan a full schema target, including
    /// deterministic Postgres RLS statements when policy allows planning them.
    pub async fn plan_schema_target(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        target: &SchemaTarget,
    ) -> crate::Result<PlannedSchemaTarget>
    where
        B: IntrospectionBackend,
    {
        self.plan_schema_target_with_options(version, description, target, PlanOptions::default())
            .await
    }

    /// Introspect the live database and plan a full schema target using explicit
    /// planning options.
    pub async fn plan_schema_target_with_options(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        target: &SchemaTarget,
        options: PlanOptions,
    ) -> crate::Result<PlannedSchemaTarget>
    where
        B: IntrospectionBackend,
    {
        self.plan_schema_target_with_replacements(
            version,
            description,
            target,
            options,
            PlanSettings::default_replacements(),
        )
        .await
    }

    /// Introspect the live database and plan a full schema target using explicit
    /// planning options and a scoped allowlist of reviewed opaque catalog
    /// indexes that may be replaced.
    pub async fn plan_schema_target_with_replacements(
        &self,
        version: impl Into<String>,
        description: impl Into<String>,
        target: &SchemaTarget,
        options: PlanOptions,
        replacements: &OpaqueIndexReplacements,
    ) -> crate::Result<PlannedSchemaTarget>
    where
        B: IntrospectionBackend,
    {
        ensure_planning_policy(self.policy(), "plan schema target")?;
        target.schema.validate_physical_contract()?;
        // The plan would install the change journal recorder. Refuse a target
        // in which the database changes rows the journal cannot record.
        #[cfg(feature = "postgres")]
        if cfg!(feature = "change-journal")
            && B::DIALECT == super::DatabaseBackend::Postgres
            && matches!(
                self.policy(),
                SchemaPolicy::Managed | SchemaPolicy::PlanOnly
            )
        {
            super::rls::refuse_change_journal_cascade_gaps(&target.schema)?;
        }
        let version = version.into();
        let description = description.into();
        let current = B::introspect_schema_including(
            self.database.pool(),
            &declared_tables([&target.schema]),
        )
        .await?;
        let planned_current = schema_current_for_plan(&current, &target.schema, options);
        let retention_context = sqlite_retention_context::<B>(
            self.database.pool(),
            creates_purge_table(&current, &target.schema),
        )
        .await?;
        let migration = plan_migration_for_backend::<B>(
            version.clone(),
            description.clone(),
            Some(current.stable_hash()),
            target.schema.stable_hash(),
            &planned_current,
            &target.schema,
            PlanSettings::new(options, replacements)
                .with_sqlite_retention_context(retention_context),
        )?;
        refuse_taken_search_helpers::<B>(self.database.pool(), &migration).await?;
        let rls = build_schema_target_rls_plan(B::DIALECT, self.policy(), target);
        let mut statements = migration.statements.clone();
        statements.extend(rls.statements.clone());
        let target_hash = target.stable_hash();
        let plan_hash = stable_plan_hash(B::DIALECT.name(), &migration.steps, &statements);
        Ok(PlannedSchemaTarget {
            version,
            description,
            backend: B::DIALECT.name(),
            source_schema_hash: migration.source_schema_hash.clone(),
            target_schema_hash: migration.target_schema_hash.clone(),
            target_hash,
            plan_hash,
            migration,
            rls,
            statements,
        })
    }

    /// Supplement a matching introspected index with catalog properties the
    /// schema model can omit. Require an unfiltered index with no included
    /// columns and the expected number of key columns.
    ///
    /// # Errors
    ///
    /// Returns an error if the catalog query fails.
    #[doc(hidden)]
    pub async fn index_has_only_plain_keys(
        &self,
        table: &str,
        index: &str,
        key_count: i64,
    ) -> crate::Result<bool>
    where
        B: IntrospectionBackend,
    {
        use super::dialect::SqlDialect;
        use super::{DatabaseBackend, SqlValue};

        let backend = B::DIALECT;
        let (sql, binds) = match backend {
            DatabaseBackend::Sqlite => (
                // SQLite parses the WHERE clause into index_list.partial. A
                // text search in the stored DDL could miss comments or whitespace.
                "SELECT 1 FROM main.sqlite_master AS i
                 JOIN pragma_index_list(?1, 'main') AS il ON il.name = i.name
                 WHERE i.type = 'index' AND i.tbl_name = ?1 AND i.name = ?2
                   AND i.sql IS NOT NULL AND il.partial = 0
                   AND (SELECT COUNT(*) FROM pragma_index_xinfo(?2, 'main') WHERE key = 1) = ?3
                   AND NOT EXISTS (
                       SELECT 1 FROM temp.sqlite_master WHERE type = 'index' AND name = ?2
                   )",
                vec![
                    SqlValue::String(backend.table_name_part(table)),
                    SqlValue::String(index.to_owned()),
                    SqlValue::Int(key_count),
                ],
            ),
            DatabaseBackend::Postgres => (
                "SELECT 1 FROM pg_catalog.pg_index AS ix
                 JOIN pg_catalog.pg_class AS t ON t.oid OPERATOR(pg_catalog.=) ix.indrelid
                 JOIN pg_catalog.pg_namespace AS n ON n.oid OPERATOR(pg_catalog.=) t.relnamespace
                 WHERE ix.indrelid OPERATOR(pg_catalog.=) pg_catalog.to_regclass($1)::pg_catalog.oid
                   AND ix.indexrelid OPERATOR(pg_catalog.=) pg_catalog.to_regclass($2)::pg_catalog.oid
                   AND ($4::pg_catalog.bool OR n.nspname OPERATOR(pg_catalog.=) pg_catalog.current_schema())
                   AND ix.indpred IS NULL AND ix.indexprs IS NULL
                   AND ix.indnatts OPERATOR(pg_catalog.=) ix.indnkeyatts
                   AND ix.indnkeyatts OPERATOR(pg_catalog.=) $3::pg_catalog.int8",
                vec![
                    SqlValue::String(backend.render_table_identifier_path(table)),
                    SqlValue::String(backend.quote_identifier(index)),
                    SqlValue::Int(key_count),
                    SqlValue::Bool(super::dialect::postgres_resolved_identifier_parts(table).len() > 1),
                ],
            ),
            DatabaseBackend::Mssql => {
                let Some((schema, name)) = backend.mssql_schema_and_table(table) else {
                    return Ok(false);
                };
                (
                    "SELECT 1 FROM sys.indexes AS i
                     WHERE i.object_id = OBJECT_ID(@P1) AND i.object_id = OBJECT_ID(@P2)
                       AND i.name = @P3 AND i.has_filter = 0 AND i.filter_definition IS NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM sys.index_columns AS ic
                           WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id
                             AND ic.is_included_column = 1
                       )
                       AND (SELECT COUNT_BIG(*) FROM sys.index_columns AS ic
                            WHERE ic.object_id = i.object_id AND ic.index_id = i.index_id
                              AND ic.key_ordinal > 0) = @P4",
                    vec![
                        SqlValue::String(backend.render_table_identifier_path(table)),
                        SqlValue::String(format!(
                            "{}.{}",
                            backend.delimit_raw_identifier(&schema),
                            backend.delimit_raw_identifier(&name),
                        )),
                        SqlValue::String(index.to_owned()),
                        SqlValue::Int(key_count),
                    ],
                )
            }
            DatabaseBackend::Mysql => return Ok(false),
        };
        Ok(!B::fetch_rows(self.database.pool(), sql, &binds)
            .await?
            .is_empty())
    }

    /// Check existing rows for repeated keys of unique indexes the plan creates.
    ///
    /// This read-only check is available to hosts that apply DDL externally,
    /// including SQL Server hosts. It uses the same preflight as managed
    /// migration application. See [`UniqueIndexDuplicates`](super::UniqueIndexDuplicates)
    /// for coverage. Run it with a connection that can see every affected row
    /// and prevent concurrent writes and schema changes through application.
    ///
    /// # Errors
    ///
    /// Returns an error for a repeated key, a plan for a different backend,
    /// an unsupported backend or step, unavailable restore state or an active
    /// restore, or a failed database read.
    pub async fn preflight_unique_indexes(&self, plan: &PlannedMigration) -> crate::Result<()>
    where
        B: IntrospectionBackend,
    {
        if plan.backend != B::DIALECT.name() {
            return Err(sqlx::Error::Protocol(format!(
                "Migration {} is for {}, preflight uses {}",
                plan.version,
                plan.backend,
                B::DIALECT.name()
            )));
        }
        if B::DIALECT == super::DatabaseBackend::Mysql {
            return Err(sqlx::Error::Protocol(
                "Unique index preflight is unavailable on MySQL".to_owned(),
            ));
        }
        validate_migration_step_capabilities(
            B::DIALECT,
            plan.steps.iter().map(|step| StepRef::from(&step.step)),
        )?;
        self.database
            .check_restore_state_for_schema_validation()
            .await?;
        refuse_unique_index_duplicates::<B>(self.database.pool(), plan).await
    }

    /// Apply a planned migration according to [`ApplyOptions`].
    ///
    /// This method is only available for backends that implement
    /// [`MigrationBackend`].
    ///
    /// # Idempotency
    ///
    /// A version already recorded in `__graphql_orm_migrations` is a no-op
    /// **only** when the plan has no remaining work (empty steps and
    /// statements). That covers restart paths that replan the same version
    /// against an already-current schema.
    ///
    /// If the version is already recorded **and** the plan still contains steps
    /// or statements, apply fails closed. That indicates schema drift or unsafe
    /// version reuse, not a successful prior application of this plan.
    pub async fn apply_migration(
        &self,
        plan: &PlannedMigration,
        options: ApplyOptions,
    ) -> crate::Result<AppliedMigrationReport>
    where
        B: MigrationBackend,
    {
        ensure_managed_policy(self.policy(), "apply schema migration")?;
        reject_disallowed_risks(B::DIALECT, plan, &options)?;
        if let Some(expected) = &options.expected_current_schema_hash
            && plan.source_schema_hash.as_ref() != Some(expected)
        {
            return Err(sqlx::Error::Protocol(format!(
                "Schema migration baseline hash mismatch: expected {}, planned {:?}",
                expected, plan.source_schema_hash
            )));
        }

        if options.dry_run {
            return Ok(AppliedMigrationReport {
                version: plan.version.clone(),
                dry_run: true,
                statements_applied: 0,
                already_applied: false,
            });
        }

        refuse_taken_search_helpers::<B>(self.database.pool(), plan).await?;
        refuse_unique_index_duplicates::<B>(self.database.pool(), plan).await?;
        B::preflight_migration_statements(self.database.pool(), &plan.statements).await?;
        B::prepare_migration_runtime(self.database.pool()).await?;
        if let Some(report) = resolve_recorded_version_apply::<B>(
            self.database.pool(),
            &plan.version,
            migration_remaining_work(plan),
        )
        .await?
        {
            return Ok(report);
        }

        let metadata = MigrationApplicationMetadata {
            backend: B::DIALECT.name(),
            graphql_orm_version: env!("CARGO_PKG_VERSION"),
            source_schema_hash: plan.source_schema_hash.clone(),
            target_schema_hash: plan.target_schema_hash.clone(),
            plan_hash: plan.plan_hash.clone(),
            policy: self.policy(),
        };
        B::apply_migration_statements_transactionally(
            self.database.pool(),
            &plan.version,
            &plan.description,
            &plan.statements,
            Some(&metadata),
            options.record_history,
        )
        .await?;

        Ok(AppliedMigrationReport {
            version: plan.version.clone(),
            dry_run: false,
            statements_applied: plan.statements.len(),
            already_applied: false,
        })
    }

    /// Apply a planned full schema target transactionally.
    ///
    /// Idempotency is evaluated against the **full** schema-target plan
    /// (table migration steps/statements, RLS statements, and the combined
    /// `plan.statements` that will actually execute)—not only
    /// `plan.migration`. An empty nested migration with remaining RLS (or other
    /// combined) statements is **not** treated as already applied.
    pub async fn apply_schema_target(
        &self,
        plan: &PlannedSchemaTarget,
        options: ApplyOptions,
    ) -> crate::Result<AppliedMigrationReport>
    where
        B: MigrationBackend,
    {
        ensure_managed_policy(self.policy(), "apply schema target")?;
        reject_disallowed_risks(B::DIALECT, &plan.migration, &options)?;
        if let Some(expected) = &options.expected_current_schema_hash
            && plan.source_schema_hash.as_ref() != Some(expected)
        {
            return Err(sqlx::Error::Protocol(format!(
                "Schema target baseline hash mismatch: expected {}, planned {:?}",
                expected, plan.source_schema_hash
            )));
        }

        if options.dry_run {
            return Ok(AppliedMigrationReport {
                version: plan.version.clone(),
                dry_run: true,
                statements_applied: 0,
                already_applied: false,
            });
        }

        refuse_taken_search_helpers::<B>(self.database.pool(), &plan.migration).await?;
        refuse_unique_index_duplicates::<B>(self.database.pool(), &plan.migration).await?;
        B::preflight_migration_statements(self.database.pool(), &plan.statements).await?;
        B::prepare_migration_runtime(self.database.pool()).await?;
        if let Some(report) = resolve_recorded_version_apply::<B>(
            self.database.pool(),
            &plan.version,
            schema_target_remaining_work(plan),
        )
        .await?
        {
            return Ok(report);
        }

        let metadata = MigrationApplicationMetadata {
            backend: B::DIALECT.name(),
            graphql_orm_version: env!("CARGO_PKG_VERSION"),
            source_schema_hash: plan.source_schema_hash.clone(),
            target_schema_hash: plan.target_hash.clone(),
            plan_hash: plan.plan_hash.clone(),
            policy: self.policy(),
        };
        B::apply_migration_statements_transactionally(
            self.database.pool(),
            &plan.version,
            &plan.description,
            &plan.statements,
            Some(&metadata),
            options.record_history,
        )
        .await?;

        Ok(AppliedMigrationReport {
            version: plan.version.clone(),
            dry_run: false,
            statements_applied: plan.statements.len(),
            already_applied: false,
        })
    }

    /// Return the latest version recorded in `__graphql_orm_migrations`.
    pub async fn current_version(&self) -> crate::Result<Option<String>>
    where
        B: MigrationBackend,
    {
        Ok(applied_migration_records::<B>(self.database.pool())
            .await?
            .last()
            .map(|record| record.version.clone()))
    }

    /// Plan a forward upgrade through a [`SchemaAbi`] to the requested target version.
    pub async fn plan_upgrade(
        &self,
        abi: &SchemaAbi,
        target_version: &str,
    ) -> crate::Result<PlannedSchemaUpgrade>
    where
        B: MigrationBackend,
    {
        ensure_planning_policy(self.policy(), "plan schema ABI upgrade")?;
        let current_version = self.current_version().await?;
        let path = abi.path(current_version.as_deref(), target_version)?;
        let mut current_schema = B::introspect_schema_including(
            self.database.pool(),
            &declared_tables(path.iter().map(|stage| &stage.target_schema)),
        )
        .await?;
        let mut source_schema_hash = current_schema.stable_hash();
        // A live table that no stage of the ABI declares is not the ORM's to
        // drop: it is left out of the plan.
        retain_stage_tables(
            &mut current_schema,
            abi.stages.iter().map(|stage| &stage.target_schema),
        );
        let mut stages = Vec::new();

        let mut retention_context = sqlite_retention_context::<B>(
            self.database.pool(),
            path.iter()
                .any(|stage| creates_purge_table(&current_schema, &stage.target_schema)),
        )
        .await?;
        // A live purge table proves the context, also when a stage drops that
        // table and a later one creates it again.
        retention_context = retention_context_after(retention_context, &current_schema);
        for stage in path {
            let planned = plan_migration_for_backend::<B>(
                stage.version.clone(),
                stage.description.clone(),
                Some(source_schema_hash),
                stage.target_schema_hash.clone(),
                &current_schema,
                &stage.target_schema,
                PlanSettings::default_settings().with_sqlite_retention_context(retention_context),
            )?;
            retention_context = retention_context_after(retention_context, &stage.target_schema);
            current_schema = schema_after_stage(&current_schema, &stage.target_schema);
            source_schema_hash = current_schema.stable_hash();
            stages.push(planned);
        }

        Ok(PlannedSchemaUpgrade { stages })
    }

    /// Apply a forward upgrade through a [`SchemaAbi`] to the requested target version.
    pub async fn apply_upgrade(
        &self,
        abi: &SchemaAbi,
        target_version: &str,
        options: ApplyOptions,
    ) -> crate::Result<AppliedSchemaUpgrade>
    where
        B: MigrationBackend,
    {
        ensure_managed_policy(self.policy(), "apply schema ABI upgrade")?;
        if options.require_clean_schema {
            self.validate_current_baseline(abi).await?;
        }
        let planned = self.plan_upgrade(abi, target_version).await?;
        // Admit every stage before applying any, so a refused later stage
        // cannot leave earlier stages applied.
        for plan in &planned.stages {
            reject_disallowed_risks(B::DIALECT, plan, &options)?;
        }
        // The expected baseline describes the live schema, which only the
        // first stage starts from; later stages start from the previous
        // stage's target. Check it once, before any stage runs.
        if let (Some(expected), Some(first)) = (
            &options.expected_current_schema_hash,
            planned.stages.first(),
        ) && first.source_schema_hash.as_ref() != Some(expected)
        {
            return Err(sqlx::Error::Protocol(format!(
                "Schema migration baseline hash mismatch: expected {}, planned {:?}",
                expected, first.source_schema_hash
            )));
        }
        let stage_options = ApplyOptions {
            expected_current_schema_hash: None,
            ..options
        };
        let mut applied = Vec::new();
        for plan in &planned.stages {
            applied.push(self.apply_migration(plan, stage_options.clone()).await?);
        }
        Ok(AppliedSchemaUpgrade { applied })
    }

    async fn validate_current_baseline(&self, abi: &SchemaAbi) -> crate::Result<()>
    where
        B: MigrationBackend,
    {
        let Some(current_version) = self.current_version().await? else {
            return Ok(());
        };
        let Some(current_stage) = abi.stage(&current_version) else {
            return Err(sqlx::Error::Protocol(format!(
                "Current schema ABI version {current_version} is not present in the ABI"
            )));
        };
        let current_schema = B::introspect_schema_including(
            self.database.pool(),
            &declared_tables([&current_stage.target_schema]),
        )
        .await?;
        let report = self.validate(&current_schema, &current_stage.target_schema)?;
        if report.has_errors() {
            return Err(sqlx::Error::Protocol(format!(
                "Current database schema does not match ABI version {current_version}; validation produced {} diagnostics",
                report.diagnostics.len()
            )));
        }
        Ok(())
    }
}

/// Compare the live schema `current` with the declared schema `target` and report
/// every difference as diagnostics, without a database. Missing tables, columns and
/// indexes, missing extensions (`backend` `"postgres"`), and primary-key, type and
/// nullability mismatches are errors; tables and columns the target does not declare
/// are warnings. A policy that forbids entity writes adds an informational diagnostic
/// per table with non-key columns. `backend` is the dialect name (`"sqlite"`, `"postgres"` or
/// `"mssql"`) and selects dialect-specific comparison. The report carries the stable
/// hashes of both schemas.
pub fn validate_schema_models(
    backend: &'static str,
    policy: SchemaPolicy,
    current: &SchemaModel,
    target: &SchemaModel,
) -> SchemaValidationReport {
    validate_schema_views(
        backend,
        policy,
        &SchemaRef::from(current),
        &SchemaRef::from(target),
    )
}
pub(super) fn validate_schema_views(
    backend: &'static str,
    policy: SchemaPolicy,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
) -> SchemaValidationReport {
    let current_tables = current
        .tables
        .iter()
        .map(|table| (table.table_name.as_str(), table))
        .collect::<std::collections::BTreeMap<_, _>>();
    let target_tables = target
        .tables
        .iter()
        .map(|table| (table.table_name.as_str(), table))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut diagnostics = Vec::new();

    if backend == "postgres" {
        let current_extensions = current
            .extensions
            .iter()
            .map(|extension| extension.to_ascii_lowercase())
            .collect::<std::collections::BTreeSet<_>>();
        for extension in target.extensions {
            if !current_extensions.contains(&extension.to_ascii_lowercase()) {
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Error,
                    SchemaDiagnosticKind::UnsupportedBackendCapability,
                    None,
                    None,
                    format!("Missing database extension {extension}"),
                ));
            }
        }
    }

    for (table_name, target_table) in &target_tables {
        let Some(current_table) = current_tables.get(table_name) else {
            diagnostics.push(diagnostic(
                SchemaDiagnosticSeverity::Error,
                SchemaDiagnosticKind::MissingTable,
                Some((*table_name).to_string()),
                None,
                format!("Missing table {table_name}"),
            ));
            continue;
        };

        let primary_keys_match = if backend == "mssql" {
            let dialect = super::dialect::DatabaseBackend::Mssql;
            current_table.primary_keys().len() == target_table.primary_keys().len()
                && current_table
                    .primary_keys()
                    .iter()
                    .zip(target_table.primary_keys())
                    .all(|(current_pk, target_pk)| {
                        dialect.table_name_part(current_pk) == dialect.table_name_part(target_pk)
                    })
        } else {
            current_table.primary_keys() == target_table.primary_keys()
        };
        if !primary_keys_match {
            diagnostics.push(diagnostic(
                SchemaDiagnosticSeverity::Error,
                SchemaDiagnosticKind::PrimaryKeyMismatch,
                Some((*table_name).to_string()),
                None,
                format!(
                    "Primary key mismatch on {table_name}: current ({}) target ({})",
                    current_table.primary_keys().join(", "),
                    target_table.primary_keys().join(", ")
                ),
            ));
        }

        let current_columns = current_table
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column))
            .collect::<std::collections::BTreeMap<_, _>>();
        let target_columns = target_table
            .columns
            .iter()
            .map(|column| (column.name.as_str(), column))
            .collect::<std::collections::BTreeMap<_, _>>();

        for (column_name, target_column) in &target_columns {
            let Some(current_column) = current_columns.get(column_name) else {
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Error,
                    SchemaDiagnosticKind::MissingColumn,
                    Some((*table_name).to_string()),
                    Some((*column_name).to_string()),
                    format!("Missing column {table_name}.{column_name}"),
                ));
                continue;
            };
            let type_matches = if backend == "mssql" {
                super::migrations::mssql_column_types_match(
                    &current_column.sql_type,
                    &target_column.sql_type,
                )
            } else {
                current_column
                    .sql_type
                    .eq_ignore_ascii_case(&target_column.sql_type)
            };
            if !type_matches {
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Error,
                    SchemaDiagnosticKind::TypeMismatch,
                    Some((*table_name).to_string()),
                    Some((*column_name).to_string()),
                    format!(
                        "Type mismatch on {table_name}.{column_name}: current {} target {}",
                        current_column.sql_type, target_column.sql_type
                    ),
                ));
            }
            if current_column.nullable != target_column.nullable {
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Error,
                    SchemaDiagnosticKind::NullabilityMismatch,
                    Some((*table_name).to_string()),
                    Some((*column_name).to_string()),
                    format!("Nullability mismatch on {table_name}.{column_name}"),
                ));
            }
        }

        for column_name in current_columns.keys() {
            if !target_columns.contains_key(column_name) {
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Warning,
                    SchemaDiagnosticKind::ExtraColumn,
                    Some((*table_name).to_string()),
                    Some((*column_name).to_string()),
                    format!("Extra column {table_name}.{column_name}"),
                ));
            }
        }

        let current_indexes = current_table
            .indexes
            .iter()
            .map(|index| (index.name, index))
            .collect::<std::collections::BTreeMap<_, _>>();
        for target_index in &target_table.indexes {
            let Some(current_index) = current_indexes.get(target_index.name) else {
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Error,
                    SchemaDiagnosticKind::IndexMismatch,
                    Some((*table_name).to_string()),
                    None,
                    format!("Missing index {} on {table_name}", target_index.name),
                ));
                continue;
            };
            if *current_index != target_index {
                let name = target_index.name;
                let message = if current_index.has_opaque_catalog_metadata() {
                    opaque_index_mismatch_message(table_name, name)
                } else {
                    format!("Index mismatch on {table_name}.{name}")
                };
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Error,
                    SchemaDiagnosticKind::IndexMismatch,
                    Some((*table_name).to_string()),
                    None,
                    message,
                ));
            }
        }
    }

    for table_name in current_tables.keys() {
        if !target_tables.contains_key(table_name) {
            diagnostics.push(diagnostic(
                SchemaDiagnosticSeverity::Warning,
                SchemaDiagnosticKind::ExtraTable,
                Some((*table_name).to_string()),
                None,
                format!("Extra table {table_name}"),
            ));
        }
    }

    if !policy.allows_entity_writes() {
        for table in &target.tables {
            if table.columns.iter().any(|column| !column.is_primary_key) {
                diagnostics.push(diagnostic(
                    SchemaDiagnosticSeverity::Info,
                    SchemaDiagnosticKind::WriteFieldOnReadOnlyBackend,
                    Some(table.table_name.clone()),
                    None,
                    format!(
                        "Schema policy {policy} is read-only; generated write paths must remain unavailable for {}",
                        table.table_name
                    ),
                ));
            }
        }
    }

    SchemaValidationReport {
        backend,
        policy,
        current_schema_hash: Some(current.stable_hash()),
        target_schema_hash: target.stable_hash(),
        diagnostics,
    }
}

fn diagnostic(
    severity: SchemaDiagnosticSeverity,
    kind: SchemaDiagnosticKind,
    table: Option<String>,
    column: Option<String>,
    message: String,
) -> SchemaDiagnostic {
    SchemaDiagnostic {
        severity,
        kind,
        table,
        column,
        message,
    }
}

/// Whether `target` declares a purge-enabled table that `current` lacks.
pub(super) fn creates_purge_table(current: &SchemaModel, target: &SchemaModel) -> bool {
    target.tables.iter().any(|table| {
        table.retention_purge
            && !current
                .tables
                .iter()
                .any(|live| live.table_name == table.table_name)
    })
}

/// The shared SQLite retention context after `target` has been applied. It
/// outlives the tables that use it.
pub(super) fn retention_context_after(
    context: SqliteRetentionContext,
    target: &SchemaModel,
) -> SqliteRetentionContext {
    if target.tables.iter().any(|table| table.retention_purge) {
        SqliteRetentionContext::Usable
    } else {
        context
    }
}

/// Every table path the given targets declare, for
/// [`IntrospectionBackend::introspect_schema_including`].
pub(super) fn declared_tables<'a>(
    targets: impl IntoIterator<Item = &'a SchemaModel>,
) -> Vec<&'a str> {
    targets
        .into_iter()
        .flat_map(|target| target.tables.iter())
        .map(|table| table.table_name.as_str())
        .collect()
}

/// Keep only the live tables that some stage declares.
pub(super) fn retain_stage_tables<'a>(
    current: &mut SchemaModel,
    stages: impl IntoIterator<Item = &'a SchemaModel>,
) {
    let declared = stages
        .into_iter()
        .flat_map(|target| target.tables.iter())
        .map(|table| table.table_name.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    current
        .tables
        .retain(|table| declared.contains(table.table_name.as_str()));
}

fn schema_current_for_plan(
    current: &SchemaModel,
    target: &SchemaModel,
    options: PlanOptions,
) -> SchemaModel {
    if !options.ignore_unmanaged_tables {
        return current.clone();
    }

    let target_tables = target
        .tables
        .iter()
        .map(|table| table.table_name.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let mut scoped = current.clone();
    scoped
        .tables
        .retain(|table| target_tables.contains(table.table_name.as_str()));
    scoped
}

/// Summary of remaining work used for recorded-version apply decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RemainingPlanWork {
    pub(super) migration_steps: usize,
    pub(super) migration_statements: usize,
    pub(super) rls_statements: usize,
    pub(super) combined_statements: usize,
}

impl RemainingPlanWork {
    fn has_remaining_work(self) -> bool {
        self.migration_steps > 0
            || self.migration_statements > 0
            || self.rls_statements > 0
            || self.combined_statements > 0
    }
}

fn migration_remaining_work(plan: &PlannedMigration) -> RemainingPlanWork {
    RemainingPlanWork {
        migration_steps: plan.steps.len(),
        migration_statements: plan.statements.len(),
        rls_statements: 0,
        combined_statements: plan.statements.len(),
    }
}

fn schema_target_remaining_work(plan: &PlannedSchemaTarget) -> RemainingPlanWork {
    RemainingPlanWork {
        migration_steps: plan.migration.steps.len(),
        migration_statements: plan.migration.statements.len(),
        rls_statements: plan.rls.statements.len(),
        // Combined statements are what apply_schema_target actually executes.
        combined_statements: plan.statements.len(),
    }
}

/// Decide how to treat a plan whose version may already be in history.
///
/// - Not recorded → `Ok(None)` (caller should apply).
/// - Recorded + empty plan → `Ok(Some(already_applied report))`.
/// - Recorded + non-empty plan → `Err` (fail closed; do not pretend success).
async fn resolve_recorded_version_apply<B: MigrationBackend>(
    pool: &B::Pool,
    version: &str,
    work: RemainingPlanWork,
) -> crate::Result<Option<AppliedMigrationReport>> {
    recorded_version_report(
        version,
        work,
        applied_version_set::<B>(pool).await?.contains(version),
    )
}

pub(super) fn recorded_version_report(
    version: &str,
    work: RemainingPlanWork,
    recorded: bool,
) -> crate::Result<Option<AppliedMigrationReport>> {
    if !recorded {
        return Ok(None);
    }

    if work.has_remaining_work() {
        return Err(sqlx::Error::Protocol(format!(
            "Migration version {version} is already recorded in {}, but the plan still has remaining work \
(migration_steps={}, migration_statements={}, rls_statements={}, combined_statements={}). \
This usually means schema drift after the version was applied, unsafe reuse of a migration version, \
or unapplied RLS/schema-target statements that were not part of the nested table migration alone. \
Refuse to treat the plan as already applied.",
            super::execution::MIGRATION_HISTORY_TABLE,
            work.migration_steps,
            work.migration_statements,
            work.rls_statements,
            work.combined_statements,
        )));
    }

    Ok(Some(AppliedMigrationReport {
        version: version.to_string(),
        dry_run: false,
        statements_applied: 0,
        already_applied: true,
    }))
}

/// Refuse a plan that would create a search helper table whose name is
/// already taken in the live database by something other than its own base
/// table. Read-only; runs before any statement of the plan.
async fn refuse_taken_search_helpers<B: OrmBackend>(
    pool: &B::Pool,
    plan: &PlannedMigration,
) -> crate::Result<()> {
    let steps = plan
        .steps
        .iter()
        .map(|step| StepRef::from(&step.step))
        .collect::<Vec<_>>();
    match super::migrations::search_helper_taken::<B>(pool, &steps).await? {
        Some(conflict) => Err(conflict.into_error()),
        None => Ok(()),
    }
}

/// Refuses a plan before any of its statements run when existing rows repeat
/// the key of a unique index the plan creates.
async fn refuse_unique_index_duplicates<B: OrmBackend>(
    pool: &B::Pool,
    plan: &PlannedMigration,
) -> crate::Result<()> {
    let steps = plan
        .steps
        .iter()
        .map(|step| StepRef::from(&step.step))
        .collect::<Vec<_>>();
    match super::migrations::unique_index_duplicates::<B>(pool, &steps).await? {
        Some(duplicates) => Err(duplicates.into_error()),
        None => Ok(()),
    }
}

fn plan_migration_for_backend<B: OrmBackend>(
    version: String,
    description: String,
    source_schema_hash: Option<String>,
    target_schema_hash: String,
    current: &SchemaModel,
    target: &SchemaModel,
    settings: PlanSettings<'_>,
) -> crate::Result<PlannedMigration> {
    if let Some(conflict) = super::migrations::table_identifier_conflict(
        B::DIALECT,
        target.tables.iter().map(|table| table.table_name.as_str()),
    ) {
        return Err(conflict.into_error());
    }
    // Two entities of the target that need one search helper table, whether
    // or not this plan creates both.
    if let Some(conflict) = super::migrations::search_helper_collision_among(
        B::DIALECT,
        target.tables.iter().flat_map(|table| &table.search_indexes),
    ) {
        return Err(conflict.into_error());
    }
    let plan = try_build_migration_plan_with_settings(B::DIALECT, current, target, settings)?;
    validate_migration_step_capabilities(B::DIALECT, plan.steps.iter().map(StepRef::from))?;
    let steps = classify_migration_steps_for_backend(B::DIALECT, &plan.steps, current);
    let plan_hash = stable_plan_hash(B::DIALECT.name(), &steps, &plan.statements);
    Ok(PlannedMigration {
        version,
        description,
        backend: B::DIALECT.name(),
        source_schema_hash,
        target_schema_hash,
        plan_hash,
        steps,
        statements: plan.statements,
    })
}

fn reject_disallowed_risks(
    backend: super::DatabaseBackend,
    plan: &PlannedMigration,
    options: &ApplyOptions,
) -> crate::Result<()> {
    validate_migration_step_capabilities(
        backend,
        plan.steps.iter().map(|step| StepRef::from(&step.step)),
    )?;
    reject_migration_risks(
        &plan.version,
        plan.steps
            .iter()
            .map(|step| (step.risk, StepRef::from(&step.step))),
        options,
    )
}
/// The shared step-risk gate for every ORM-planned apply path: planned
/// migrations, schema targets, ABI upgrades, schema stages, and owned runtime
/// migrations.
///
/// `additive_only` refuses any step that is not additive; otherwise a
/// destructive step is refused unless `allow_destructive` is set. Call it
/// before any statement of the plan runs.
pub(super) fn reject_migration_risks<'a>(
    version: &str,
    mut steps: impl Iterator<Item = (MigrationRisk, StepRef<'a>)> + Clone,
    options: &ApplyOptions,
) -> crate::Result<()> {
    if options.additive_only
        && let Some(step) = steps
            .clone()
            .find(|(risk, _)| *risk != MigrationRisk::Additive)
    {
        return Err(sqlx::Error::Protocol(format!(
            "Migration {} contains non-additive step {:?}; disable additive_only to apply it",
            version, step.1
        )));
    }
    if options.allow_destructive {
        return Ok(());
    }
    if let Some(step) = steps.find(|(risk, _)| *risk == MigrationRisk::Destructive) {
        return Err(sqlx::Error::Protocol(format!(
            "Migration {} contains destructive step {:?}; set allow_destructive to apply it",
            version, step.1
        )));
    }
    Ok(())
}

fn stable_plan_hash(
    backend: &'static str,
    steps: &[PlannedMigrationStep],
    statements: &[String],
) -> String {
    stable_plan_hash_views(
        backend,
        steps
            .iter()
            .map(|step| (step.risk, StepRef::from(&step.step), step.reason.as_str())),
        statements,
    )
}
pub(super) fn stable_plan_hash_views<'a>(
    backend: &'static str,
    steps: impl IntoIterator<Item = (MigrationRisk, StepRef<'a>, &'a str)>,
    statements: &[String],
) -> String {
    let mut canonical = backend.to_string();
    canonical.push('\n');
    for (risk, step, reason) in steps {
        canonical.push_str(&format!("{:?}|{:?}|{}\n", risk, step, reason));
    }
    for statement in statements {
        canonical.push_str(statement);
        canonical.push('\n');
    }
    format!("{:016x}", fnv1a64(canonical.as_bytes()))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
