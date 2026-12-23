use super::core::{
    AppliedMigrationRecord, AppliedMigrationReport, ApplyOptions, DbAuthContext,
    MigrationApplicationMetadata, PlanSettings, PlannedSchemaStage, SchemaPolicy, SchemaStage,
    SqlValue, record_executed_query,
};
use super::migrations::{
    schema_after_stage, try_build_migration_plan_with_settings,
    validate_migration_step_capabilities,
};
use super::owned_schema::StepRef;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use super::runtime_migration::{OwnedPlannedMigration, RuntimeMigrationError};
use super::schema_manager::reject_migration_risks;
use super::{MigrationBackend, OrmBackend, SqlxBackend, WriteBackend};
use std::collections::HashSet;

/// Name of the table that records applied legacy migrations and schema stages.
/// Migration preparation creates or upgrades it; host code must not write to it,
/// and a table of this name with an unexpected shape makes preparation fail.
pub const MIGRATION_HISTORY_TABLE: &str = "__graphql_orm_migrations";
#[cfg(any(feature = "sqlite", feature = "postgres"))]
const MIGRATION_METADATA_COLUMNS: [(&str, &str); 6] = [
    ("backend", "TEXT"),
    ("graphql_orm_version", "TEXT"),
    ("source_schema_hash", "TEXT"),
    ("target_schema_hash", "TEXT"),
    ("plan_hash", "TEXT"),
    ("policy", "TEXT"),
];

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn invalid_migration_history(message: impl Into<String>) -> sqlx::Error {
    sqlx::Error::Configuration(Box::new(std::io::Error::other(format!(
        "unsafe {MIGRATION_HISTORY_TABLE} schema: {}",
        message.into()
    ))))
}

/// A legacy, hand-written migration applied by [`MigrationRunner::apply_migrations`].
///
/// Schema stages ([`SchemaStage`]) are planned and risk-checked against a schema model;
/// this type carries raw SQL that is neither.
pub struct Migration {
    /// Unique, stable key under which the migration is recorded. A migration whose
    /// version is already recorded in [`MIGRATION_HISTORY_TABLE`] is skipped.
    pub version: &'static str,
    /// Human-readable description stored with the history record.
    pub description: &'static str,
    /// SQL statements run in order, in one transaction with the history record. They
    /// are executed as written, with no placeholders and no safety classification.
    pub statements: &'static [&'static str],
}

/// Supplier of a static list of legacy [`Migration`]s. Nothing in this crate calls
/// it; hosts pass the slice to [`MigrationRunner::apply_migrations`].
pub trait MigrationSource {
    /// The migrations in application order. The default is empty.
    fn migrations() -> &'static [Migration] {
        &[]
    }
}

/// Applies legacy [`Migration`]s to a database.
#[allow(async_fn_in_trait)]
pub trait MigrationRunner {
    /// Apply, in slice order, every migration whose version is not yet recorded in
    /// [`MIGRATION_HISTORY_TABLE`].
    ///
    /// Each pending migration runs in its own transaction together with its history
    /// record, so a failure leaves earlier migrations applied and the failing one
    /// rolled back. Migrations are applied without schema metadata and without a risk
    /// check.
    ///
    /// # Errors
    ///
    /// Fails with a protocol error when the database's schema policy does not allow
    /// applying migrations (anything other than a managed schema), and propagates
    /// database errors from preparing the history table or running a migration.
    async fn apply_migrations(&self, migrations: &[Migration]) -> crate::Result<()>;
}

/// Plan and apply ordered [`SchemaStage`]s recorded in
/// `__graphql_orm_migrations`.
///
/// Stage application runs the same step-risk gate as
/// [`SchemaManager::apply_migration`](super::SchemaManager::apply_migration):
/// every pending stage is classified and checked against [`ApplyOptions`]
/// before any stage SQL runs.
#[allow(async_fn_in_trait)]
pub trait SchemaStageRunner {
    /// Plan every stage that is not yet recorded, without changing the
    /// database. Inspect [`PlannedSchemaStage::steps`] or
    /// [`PlannedSchemaStage::highest_risk`] before applying.
    async fn plan_schema_stages(
        &self,
        stages: &[SchemaStage],
    ) -> crate::Result<Vec<PlannedSchemaStage>>;

    /// Apply pending stages with [`ApplyOptions::default`].
    ///
    /// The default options refuse any destructive step, such as dropping a
    /// table or column that is live in the database but absent from a stage
    /// target. Use
    /// [`apply_schema_stages_with_options`](Self::apply_schema_stages_with_options)
    /// with `allow_destructive: true` after reviewing the plan.
    async fn apply_schema_stages(&self, stages: &[SchemaStage]) -> crate::Result<()> {
        self.apply_schema_stages_with_options(stages, ApplyOptions::default())
            .await
            .map(|_| ())
    }

    /// Apply pending stages according to [`ApplyOptions`].
    ///
    /// All pending stages are planned and admitted before any stage SQL runs:
    /// a stage containing a destructive step is refused unless
    /// `allow_destructive` is set, and `additive_only` refuses any step that is
    /// not additive. `dry_run` plans and admits the stages and returns reports
    /// without executing stage SQL; planning may still prepare the
    /// `__graphql_orm_migrations` ledger table, creating or upgrading it.
    /// `expected_current_schema_hash`, when set, must
    /// equal the stable hash of the introspected live schema. Stages always
    /// record history, so `record_history: false` is refused.
    /// `require_clean_schema` applies to ABI upgrades only and is not used here.
    ///
    /// Returns one report per pending stage, in stage order.
    async fn apply_schema_stages_with_options(
        &self,
        stages: &[SchemaStage],
        options: ApplyOptions,
    ) -> crate::Result<Vec<AppliedMigrationReport>>;
}

impl<B> MigrationRunner for crate::db::Database<B>
where
    B: MigrationBackend,
{
    async fn apply_migrations(&self, migrations: &[Migration]) -> crate::Result<()> {
        ensure_managed_policy(self.schema_policy(), "apply legacy migrations")?;
        B::prepare_migration_runtime(self.pool()).await?;
        let mut applied_versions = applied_version_set::<B>(self.pool()).await?;
        for migration in migrations {
            if applied_versions.contains(migration.version) {
                continue;
            }
            B::apply_migration_statements_transactionally(
                self.pool(),
                migration.version,
                migration.description,
                migration.statements,
                None,
                true,
            )
            .await?;
            applied_versions.insert(migration.version.to_string());
        }
        Ok(())
    }
}

impl<B> SchemaStageRunner for crate::db::Database<B>
where
    B: MigrationBackend,
{
    async fn plan_schema_stages(
        &self,
        stages: &[SchemaStage],
    ) -> crate::Result<Vec<PlannedSchemaStage>> {
        plan_pending_schema_stages::<B>(self.pool(), self.schema_policy(), stages)
            .await
            .map(|(_, planned)| planned)
    }

    async fn apply_schema_stages_with_options(
        &self,
        stages: &[SchemaStage],
        options: ApplyOptions,
    ) -> crate::Result<Vec<AppliedMigrationReport>> {
        ensure_managed_policy(self.schema_policy(), "apply schema stages")?;
        if !options.record_history {
            return Err(sqlx::Error::Protocol(
                "Schema stages are tracked in migration history; record_history must stay enabled"
                    .to_string(),
            ));
        }
        let (live_schema_hash, planned) =
            plan_pending_schema_stages::<B>(self.pool(), self.schema_policy(), stages).await?;
        if let Some(expected) = &options.expected_current_schema_hash
            && *expected != live_schema_hash
        {
            return Err(sqlx::Error::Protocol(format!(
                "Schema stage baseline hash mismatch: expected {expected}, current {live_schema_hash}"
            )));
        }
        // Admit every pending stage before any stage SQL runs, so a later
        // refused stage cannot leave earlier stages applied.
        for stage in &planned {
            admit_schema_stage(stage, &options)?;
        }

        let mut reports = Vec::with_capacity(planned.len());
        for stage in planned {
            if !options.dry_run {
                let metadata = MigrationApplicationMetadata {
                    backend: B::DIALECT.name(),
                    graphql_orm_version: env!("CARGO_PKG_VERSION"),
                    source_schema_hash: None,
                    target_schema_hash: stage.target_schema_hash.clone(),
                    plan_hash: stage.plan.stable_hash(),
                    policy: self.schema_policy(),
                };
                B::apply_migration_statements_transactionally(
                    self.pool(),
                    &stage.version,
                    &stage.description,
                    &stage.plan.statements,
                    Some(&metadata),
                    true,
                )
                .await?;
            }
            reports.push(AppliedMigrationReport {
                statements_applied: if options.dry_run {
                    0
                } else {
                    stage.plan.statements.len()
                },
                version: stage.version,
                dry_run: options.dry_run,
                already_applied: false,
            });
        }
        Ok(reports)
    }
}

/// Plan the stages not yet recorded, returning the stable hash of the live
/// schema the plans start from.
async fn plan_pending_schema_stages<B: MigrationBackend>(
    pool: &B::Pool,
    policy: SchemaPolicy,
    stages: &[SchemaStage],
) -> crate::Result<(String, Vec<PlannedSchemaStage>)> {
    ensure_planning_policy(policy, "plan schema stages")?;
    // Refuse ambiguous declarations before even preparing history-table DDL.
    for stage in stages {
        if let Some(conflict) = super::migrations::table_identifier_conflict(
            B::DIALECT,
            stage
                .target_schema
                .tables
                .iter()
                .map(|table| table.table_name.as_str()),
        ) {
            return Err(conflict.into_error());
        }
    }
    B::prepare_migration_runtime(pool).await?;
    validate_schema_stages(stages)?;

    let applied_versions = applied_version_set::<B>(pool).await?;
    ensure_applied_stages_form_prefix(stages, &applied_versions)?;

    let mut current_schema = B::introspect_schema_including(
        pool,
        &super::schema_manager::declared_tables(stages.iter().map(|stage| &stage.target_schema)),
    )
    .await?;
    let live_schema_hash = current_schema.stable_hash();
    // The stages are the record of what the ORM manages. A live table that no
    // stage declares belongs to the host or another application: it is left
    // out of the plan, so no stage drops it.
    super::schema_manager::retain_stage_tables(
        &mut current_schema,
        stages.iter().map(|stage| &stage.target_schema),
    );
    let mut retention_context = super::migrations::sqlite_retention_context::<B>(
        pool,
        stages.iter().any(|stage| {
            !applied_versions.contains(&stage.version)
                && super::schema_manager::creates_purge_table(&current_schema, &stage.target_schema)
        }),
    )
    .await?;
    // A live purge table proves the context, also when a stage drops that table
    // and a later one creates it again.
    retention_context =
        super::schema_manager::retention_context_after(retention_context, &current_schema);
    let mut planned = Vec::new();

    for stage in stages {
        if applied_versions.contains(&stage.version) {
            continue;
        }

        let plan = try_build_migration_plan_with_settings(
            B::DIALECT,
            &current_schema,
            &stage.target_schema,
            PlanSettings::default_settings().with_sqlite_retention_context(retention_context),
        )?;
        retention_context =
            super::schema_manager::retention_context_after(retention_context, &stage.target_schema);
        let next_schema = schema_after_stage(&current_schema, &stage.target_schema);
        validate_migration_step_capabilities(B::DIALECT, plan.steps.iter().map(StepRef::from))?;
        planned.push(PlannedSchemaStage {
            version: stage.version.clone(),
            description: stage.description.clone(),
            target_schema_hash: stage.target_schema_hash.clone(),
            plan,
            source_schema: std::mem::replace(&mut current_schema, next_schema),
        });
    }

    Ok((live_schema_hash, planned))
}

/// Run the shared migration risk gate over one planned stage.
fn admit_schema_stage(stage: &PlannedSchemaStage, options: &ApplyOptions) -> crate::Result<()> {
    let steps = stage.steps();
    reject_migration_risks(
        &stage.version,
        steps
            .iter()
            .map(|step| (step.risk, StepRef::from(&step.step))),
        options,
    )
}

pub(crate) fn ensure_managed_policy(policy: SchemaPolicy, action: &str) -> crate::Result<()> {
    if policy.allows_application() {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(format!(
            "graphql-orm schema policy {policy} does not allow {action}"
        )))
    }
}

pub(crate) fn ensure_planning_policy(policy: SchemaPolicy, action: &str) -> crate::Result<()> {
    if policy.allows_planning() {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(format!(
            "graphql-orm schema policy {policy} does not allow {action}"
        )))
    }
}

pub(crate) fn validate_schema_stages(stages: &[SchemaStage]) -> crate::Result<()> {
    let mut seen = HashSet::new();
    for stage in stages {
        if stage.version.trim().is_empty() {
            return Err(sqlx::Error::Protocol(
                "Schema stage version must not be empty".to_string(),
            ));
        }
        if stage.description.trim().is_empty() {
            return Err(sqlx::Error::Protocol(
                "Schema stage description must not be empty".to_string(),
            ));
        }
        if !seen.insert(stage.version.clone()) {
            return Err(sqlx::Error::Protocol(format!(
                "Duplicate schema stage version: {}",
                stage.version
            )));
        }
    }
    Ok(())
}

pub(crate) fn ensure_applied_stages_form_prefix(
    stages: &[SchemaStage],
    applied_versions: &HashSet<String>,
) -> crate::Result<()> {
    let mut seen_missing = false;
    for stage in stages {
        if applied_versions.contains(&stage.version) {
            if seen_missing {
                return Err(sqlx::Error::Protocol(format!(
                    "Applied schema stage {} appears after an unapplied earlier stage; staged migrations must be a contiguous prefix",
                    stage.version
                )));
            }
        } else {
            seen_missing = true;
        }
    }
    Ok(())
}

pub(crate) async fn applied_migration_records<B: MigrationBackend>(
    pool: &B::Pool,
) -> crate::Result<Vec<AppliedMigrationRecord>> {
    B::prepare_migration_runtime(pool).await?;
    B::load_applied_migrations(pool).await
}

pub(crate) async fn applied_version_set<B: MigrationBackend>(
    pool: &B::Pool,
) -> crate::Result<HashSet<String>> {
    Ok(applied_migration_records::<B>(pool)
        .await?
        .into_iter()
        .map(|record| record.version)
        .collect())
}

#[cfg(feature = "sqlite")]
impl MigrationBackend for super::SqliteBackend {
    async fn preflight_migration_statements<S>(
        pool: &Self::Pool,
        statements: &[S],
    ) -> crate::Result<()>
    where
        S: AsRef<str> + Send + Sync,
    {
        super::migrations::sqlite_unique_rebuild::preflight(pool, statements).await
    }
    async fn prepare_migration_runtime(pool: &Self::Pool) -> crate::Result<()> {
        ensure_sqlite_migration_history_table(pool).await?;
        diagnose_unowned_sqlite_rewrite_tables(pool).await?;
        Ok(())
    }

    async fn load_applied_migrations(
        pool: &Self::Pool,
    ) -> crate::Result<Vec<AppliedMigrationRecord>> {
        load_sqlite_applied_migrations(pool).await
    }

    async fn apply_migration_statements_transactionally<S>(
        pool: &Self::Pool,
        version: &str,
        description: &str,
        statements: &[S],
        metadata: Option<&MigrationApplicationMetadata>,
        record_history: bool,
    ) -> crate::Result<()>
    where
        S: AsRef<str> + Send + Sync,
    {
        apply_sqlite_migration_statements_transactionally(
            pool,
            version,
            description,
            statements,
            metadata,
            record_history,
            None,
        )
        .await
        .map(|_| ())
        .map_err(runtime_error_to_legacy)
    }
}

#[cfg(feature = "postgres")]
impl MigrationBackend for super::PostgresBackend {
    async fn prepare_migration_runtime(pool: &Self::Pool) -> crate::Result<()> {
        ensure_postgres_migration_history_table(pool).await
    }

    async fn load_applied_migrations(
        pool: &Self::Pool,
    ) -> crate::Result<Vec<AppliedMigrationRecord>> {
        load_postgres_applied_migrations(pool).await
    }

    async fn apply_migration_statements_transactionally<S>(
        pool: &Self::Pool,
        version: &str,
        description: &str,
        statements: &[S],
        metadata: Option<&MigrationApplicationMetadata>,
        record_history: bool,
    ) -> crate::Result<()>
    where
        S: AsRef<str> + Send + Sync,
    {
        apply_postgres_migration_statements_transactionally(
            pool,
            version,
            description,
            statements,
            metadata,
            record_history,
            None,
        )
        .await
        .map(|_| ())
        .map_err(runtime_error_to_legacy)
    }
}

#[cfg(feature = "sqlite")]
async fn ensure_sqlite_migration_history_table(pool: &sqlx::SqlitePool) -> crate::Result<()> {
    super::ensure_sql_write_allowed()?;
    // Reading the migration state must work while another connection writes, so the write lock
    // is taken only when the table has to be created or upgraded.
    let current = super::sqlite_write_lease::with_connection(pool, async |connection| {
        use sqlx::Connection as _;
        let mut snapshot = connection.begin().await?;
        let current = sqlite_migration_history(&mut snapshot).await;
        snapshot.rollback().await?;
        current
    })
    .await?;
    if !current.needs_change() {
        return Ok(());
    }
    let mut lease = super::sqlite_write_lease::SqliteWriteLease::acquire(pool).await?;
    let mut transaction = lease.begin().await?;
    let result = ensure_sqlite_migration_history(&mut transaction).await;
    let (result, clean) = super::sqlite_write_lease::finish_sqlx_transaction(
        transaction,
        result,
        std::convert::identity,
    )
    .await;
    lease.finish(clean).await;
    result
}

/// The validated columns of the migration history table, or `None` when it does not exist.
#[cfg(feature = "sqlite")]
struct SqliteMigrationHistory(Option<HashSet<String>>);

#[cfg(feature = "sqlite")]
impl SqliteMigrationHistory {
    fn needs_change(&self) -> bool {
        self.0.as_ref().is_none_or(|columns| {
            !columns.contains("description")
                || MIGRATION_METADATA_COLUMNS
                    .iter()
                    .any(|(column, _)| !columns.contains(*column))
        })
    }
}

/// Read and validate the migration history table without changing it.
#[cfg(feature = "sqlite")]
async fn sqlite_migration_history(
    connection: &mut sqlx::SqliteConnection,
) -> crate::Result<SqliteMigrationHistory> {
    let exists: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(MIGRATION_HISTORY_TABLE)
            .fetch_one(&mut *connection)
            .await?;
    if exists == 0 {
        return Ok(SqliteMigrationHistory(None));
    }

    let rows = sqlx::query(&format!("PRAGMA table_info({})", MIGRATION_HISTORY_TABLE))
        .fetch_all(&mut *connection)
        .await?;
    let allowed = ["version", "description", "applied_at"]
        .into_iter()
        .chain(MIGRATION_METADATA_COLUMNS.iter().map(|(name, _)| *name))
        .collect::<HashSet<_>>();
    let mut columns = std::collections::HashMap::new();
    for row in rows {
        let name: String = sqlx::Row::try_get(&row, "name")?;
        if !allowed.contains(name.as_str()) {
            return Err(invalid_migration_history(format!(
                "unrecognized column `{name}`"
            )));
        }
        columns.insert(
            name,
            (
                sqlx::Row::try_get::<String, _>(&row, "type")?,
                sqlx::Row::try_get::<i64, _>(&row, "notnull")? != 0,
                sqlx::Row::try_get::<i64, _>(&row, "pk")?,
            ),
        );
    }
    let Some((version_type, _, version_pk)) = columns.get("version") else {
        return Err(invalid_migration_history(
            "missing required `version` column",
        ));
    };
    let Some((applied_type, applied_not_null, applied_pk)) = columns.get("applied_at") else {
        return Err(invalid_migration_history(
            "missing required `applied_at` column",
        ));
    };
    if !version_type.eq_ignore_ascii_case("TEXT") || *version_pk != 1 {
        return Err(invalid_migration_history(
            "`version` must be the sole textual primary-key identity",
        ));
    }
    if !applied_type.eq_ignore_ascii_case("TEXT") || !applied_not_null || *applied_pk != 0 {
        return Err(invalid_migration_history(
            "`applied_at` must be a non-null textual timestamp",
        ));
    }
    if columns.values().filter(|(_, _, pk)| *pk > 0).count() != 1 {
        return Err(invalid_migration_history(
            "migration history must have exactly one primary-key column",
        ));
    }
    for (column, _) in MIGRATION_METADATA_COLUMNS {
        if let Some((kind, _, pk)) = columns.get(column)
            && (!kind.eq_ignore_ascii_case("TEXT") || *pk != 0)
        {
            return Err(invalid_migration_history(format!(
                "`{column}` metadata must be text"
            )));
        }
    }
    let invalid_rows: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM {} WHERE version IS NULL OR version = ''
         OR typeof(version) != 'text' OR applied_at IS NULL OR typeof(applied_at) != 'text'",
        MIGRATION_HISTORY_TABLE
    ))
    .fetch_one(&mut *connection)
    .await?;
    if invalid_rows != 0 {
        return Err(invalid_migration_history(
            "legacy rows contain an invalid version identity or timestamp",
        ));
    }

    if let Some((description_type, description_not_null, description_pk)) =
        columns.get("description")
    {
        if !description_type.eq_ignore_ascii_case("TEXT")
            || !description_not_null
            || *description_pk != 0
        {
            return Err(invalid_migration_history(
                "`description` must be non-null text",
            ));
        }
        let invalid_descriptions: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*) FROM {} WHERE description IS NULL OR typeof(description) != 'text'",
            MIGRATION_HISTORY_TABLE
        ))
        .fetch_one(&mut *connection)
        .await?;
        if invalid_descriptions != 0 {
            return Err(invalid_migration_history(
                "current-format rows contain an invalid description",
            ));
        }
    }
    Ok(SqliteMigrationHistory(Some(columns.into_keys().collect())))
}

#[cfg(feature = "sqlite")]
async fn ensure_sqlite_migration_history(
    connection: &mut sqlx::SqliteConnection,
) -> crate::Result<()> {
    let Some(mut columns) = sqlite_migration_history(&mut *connection).await?.0 else {
        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS {} (
            version TEXT PRIMARY KEY,
            description TEXT NOT NULL,
            applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            backend TEXT,
            graphql_orm_version TEXT,
            source_schema_hash TEXT,
            target_schema_hash TEXT,
            plan_hash TEXT,
            policy TEXT
        )",
            MIGRATION_HISTORY_TABLE
        ))
        .execute(&mut *connection)
        .await?;
        return Ok(());
    };

    if !columns.contains("description") {
        let upgrade_table = "__graphql_orm_migrations_legacy_upgrade";
        sqlx::query(&format!(
            "CREATE TABLE {} (
                version TEXT PRIMARY KEY,
                description TEXT NOT NULL,
                applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                backend TEXT,
                graphql_orm_version TEXT,
                source_schema_hash TEXT,
                target_schema_hash TEXT,
                plan_hash TEXT,
                policy TEXT
            )",
            upgrade_table
        ))
        .execute(&mut *connection)
        .await?;
        let metadata_select = MIGRATION_METADATA_COLUMNS
            .iter()
            .map(|(name, _)| {
                if columns.contains(*name) {
                    (*name).to_string()
                } else {
                    "NULL".to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        sqlx::query(&format!(
            "INSERT INTO {upgrade_table}
             (version, description, applied_at, backend, graphql_orm_version,
              source_schema_hash, target_schema_hash, plan_hash, policy)
             SELECT version, 'Legacy migration ' || version, applied_at, {metadata_select}
             FROM {MIGRATION_HISTORY_TABLE}"
        ))
        .execute(&mut *connection)
        .await?;
        sqlx::query(&format!("DROP TABLE {MIGRATION_HISTORY_TABLE}"))
            .execute(&mut *connection)
            .await?;
        sqlx::query(&format!(
            "ALTER TABLE {upgrade_table} RENAME TO {MIGRATION_HISTORY_TABLE}"
        ))
        .execute(&mut *connection)
        .await?;
        columns.extend(
            MIGRATION_METADATA_COLUMNS
                .iter()
                .map(|(name, _)| (*name).to_string()),
        );
    }

    for (column, sql_type) in MIGRATION_METADATA_COLUMNS {
        if !columns.contains(column) {
            sqlx::query(&format!(
                "ALTER TABLE {} ADD COLUMN {} {}",
                MIGRATION_HISTORY_TABLE, column, sql_type
            ))
            .execute(&mut *connection)
            .await?;
        }
    }
    Ok(())
}

#[cfg(feature = "postgres")]
async fn ensure_postgres_migration_history_table(pool: &sqlx::PgPool) -> crate::Result<()> {
    super::ensure_sql_write_allowed()?;
    let mut transaction = pool.begin().await?;
    let schema_name: String = sqlx::query_scalar("SELECT pg_catalog.current_schema()")
        .fetch_one(&mut *transaction)
        .await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM information_schema.tables
            WHERE table_schema OPERATOR(pg_catalog.=) $1 AND table_name OPERATOR(pg_catalog.=) $2
        )",
    )
    .bind(&schema_name)
    .bind(MIGRATION_HISTORY_TABLE)
    .fetch_one(&mut *transaction)
    .await?;
    if !exists {
        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS {} (
            version TEXT PRIMARY KEY,
            description TEXT NOT NULL,
            applied_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
            backend TEXT,
            graphql_orm_version TEXT,
            source_schema_hash TEXT,
            target_schema_hash TEXT,
            plan_hash TEXT,
            policy TEXT
        )",
            MIGRATION_HISTORY_TABLE
        ))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        return Ok(());
    }

    sqlx::query(&format!(
        "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
        MIGRATION_HISTORY_TABLE
    ))
    .execute(&mut *transaction)
    .await?;
    let rows = sqlx::query(
        "SELECT column_name, data_type, is_nullable
         FROM information_schema.columns
         WHERE table_schema OPERATOR(pg_catalog.=) $1 AND table_name OPERATOR(pg_catalog.=) $2",
    )
    .bind(&schema_name)
    .bind(MIGRATION_HISTORY_TABLE)
    .fetch_all(&mut *transaction)
    .await?;
    let allowed = ["version", "description", "applied_at"]
        .into_iter()
        .chain(MIGRATION_METADATA_COLUMNS.iter().map(|(name, _)| *name))
        .collect::<HashSet<_>>();
    let mut columns = std::collections::HashMap::new();
    for row in rows {
        let name: String = sqlx::Row::try_get(&row, "column_name")?;
        if !allowed.contains(name.as_str()) {
            return Err(invalid_migration_history(format!(
                "unrecognized column `{name}`"
            )));
        }
        columns.insert(
            name,
            (
                sqlx::Row::try_get::<String, _>(&row, "data_type")?,
                sqlx::Row::try_get::<String, _>(&row, "is_nullable")? == "NO",
            ),
        );
    }
    let primary_keys: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname
         FROM pg_catalog.pg_index i
         JOIN pg_catalog.pg_class t ON t.oid OPERATOR(pg_catalog.=) i.indrelid
         JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) t.relnamespace
         JOIN LATERAL pg_catalog.unnest(i.indkey) AS key(attnum) ON true
         JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) t.oid AND a.attnum OPERATOR(pg_catalog.=) key.attnum
         WHERE n.nspname OPERATOR(pg_catalog.=) $1 AND t.relname OPERATOR(pg_catalog.=) $2 AND i.indisprimary",
    )
    .bind(&schema_name)
    .bind(MIGRATION_HISTORY_TABLE)
    .fetch_all(&mut *transaction)
    .await?;
    if primary_keys != ["version"] {
        return Err(invalid_migration_history(
            "`version` must be the sole primary-key identity",
        ));
    }
    if !matches!(columns.get("version"), Some((kind, true)) if kind == "text") {
        return Err(invalid_migration_history("`version` must be non-null text"));
    }
    if !matches!(columns.get("applied_at"), Some((kind, true)) if kind == "timestamp with time zone")
    {
        return Err(invalid_migration_history(
            "`applied_at` must be a non-null timestamp with time zone",
        ));
    }
    for (column, _) in MIGRATION_METADATA_COLUMNS {
        if let Some((kind, _)) = columns.get(column)
            && kind != "text"
        {
            return Err(invalid_migration_history(format!(
                "`{column}` metadata must be text"
            )));
        }
    }
    let invalid_versions: i64 = sqlx::query_scalar(&format!(
        "SELECT pg_catalog.count(*) FROM {} WHERE version::pg_catalog.text OPERATOR(pg_catalog.=) ''::pg_catalog.text",
        MIGRATION_HISTORY_TABLE
    ))
    .fetch_one(&mut *transaction)
    .await?;
    if invalid_versions != 0 {
        return Err(invalid_migration_history(
            "`version` values must be non-empty text",
        ));
    }
    if let Some((kind, not_null)) = columns.get("description") {
        if kind != "text" || !not_null {
            return Err(invalid_migration_history(
                "`description` must be non-null text",
            ));
        }
    } else {
        sqlx::query(&format!(
            "ALTER TABLE {} ADD COLUMN description TEXT",
            MIGRATION_HISTORY_TABLE
        ))
        .execute(&mut *transaction)
        .await?;
        sqlx::query(&format!(
            "UPDATE {} SET description = 'Legacy migration ' || version",
            MIGRATION_HISTORY_TABLE
        ))
        .execute(&mut *transaction)
        .await?;
        sqlx::query(&format!(
            "ALTER TABLE {} ALTER COLUMN description SET NOT NULL",
            MIGRATION_HISTORY_TABLE
        ))
        .execute(&mut *transaction)
        .await?;
    }

    // Legacy PostgreSQL helpers did not always install the default used when
    // graphql-orm records a subsequently applied managed migration. Existing
    // timestamps remain untouched; this only governs future history rows.
    sqlx::query(&format!(
        "ALTER TABLE {} ALTER COLUMN applied_at SET DEFAULT CURRENT_TIMESTAMP",
        MIGRATION_HISTORY_TABLE
    ))
    .execute(&mut *transaction)
    .await?;

    for (column, _) in MIGRATION_METADATA_COLUMNS {
        sqlx::query(&format!(
            "ALTER TABLE {} ADD COLUMN IF NOT EXISTS {} TEXT",
            MIGRATION_HISTORY_TABLE, column
        ))
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

#[cfg(feature = "sqlite")]
async fn load_sqlite_applied_migrations(
    pool: &sqlx::SqlitePool,
) -> crate::Result<Vec<AppliedMigrationRecord>> {
    let rows = super::sqlite_write_lease::with_connection(pool, async |connection| {
        sqlx::query(&format!(
            "SELECT version, description, applied_at, backend, graphql_orm_version,
                source_schema_hash, target_schema_hash, plan_hash, policy
         FROM {}
         ORDER BY version",
            MIGRATION_HISTORY_TABLE
        ))
        .fetch_all(connection)
        .await
    })
    .await?;

    rows.into_iter()
        .map(|row| {
            Ok(AppliedMigrationRecord {
                version: super::sqlite_try_get_required(&row, "version")?,
                description: super::sqlite_try_get_required(&row, "description")?,
                applied_at: sqlx::Row::try_get(&row, "applied_at")?,
                backend: sqlx::Row::try_get(&row, "backend")?,
                graphql_orm_version: sqlx::Row::try_get(&row, "graphql_orm_version")?,
                source_schema_hash: sqlx::Row::try_get(&row, "source_schema_hash")?,
                target_schema_hash: sqlx::Row::try_get(&row, "target_schema_hash")?,
                plan_hash: sqlx::Row::try_get(&row, "plan_hash")?,
                policy: sqlx::Row::try_get(&row, "policy")?,
            })
        })
        .collect()
}

#[cfg(feature = "postgres")]
async fn load_postgres_applied_migrations(
    pool: &sqlx::PgPool,
) -> crate::Result<Vec<AppliedMigrationRecord>> {
    let rows = sqlx::query(&format!(
        "SELECT version, description, applied_at::TEXT AS applied_at, backend, graphql_orm_version,
                source_schema_hash, target_schema_hash, plan_hash, policy
         FROM {}
         ORDER BY version",
        MIGRATION_HISTORY_TABLE
    ))
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|row| {
            Ok(AppliedMigrationRecord {
                version: sqlx::Row::try_get(&row, "version")?,
                description: sqlx::Row::try_get(&row, "description")?,
                applied_at: sqlx::Row::try_get(&row, "applied_at")?,
                backend: sqlx::Row::try_get(&row, "backend")?,
                graphql_orm_version: sqlx::Row::try_get(&row, "graphql_orm_version")?,
                source_schema_hash: sqlx::Row::try_get(&row, "source_schema_hash")?,
                target_schema_hash: sqlx::Row::try_get(&row, "target_schema_hash")?,
                plan_hash: sqlx::Row::try_get(&row, "plan_hash")?,
                policy: sqlx::Row::try_get(&row, "policy")?,
            })
        })
        .collect()
}

#[cfg(feature = "sqlite")]
async fn diagnose_unowned_sqlite_rewrite_tables(pool: &sqlx::SqlitePool) -> crate::Result<()> {
    // Rebuild DDL and history are committed in one transaction. SQLite rolls back
    // interrupted rebuilds; no released bookkeeping proves ownership of a table
    // left outside that transaction. A name (even with an identical target schema
    // and an existing original) is not permission to delete host data.
    let names: Vec<String> = super::sqlite_write_lease::with_connection(pool, async |connection| {
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .fetch_all(connection)
            .await
    })
    .await?;

    for name in names {
        if name.starts_with("__graphql_orm_") && name.ends_with("_new") {
            // Debug formatting escapes control characters in host-controlled names.
            tracing::warn!(
                target: "graphql_orm::migrations",
                table = ?name,
                "preserving SQLite table: no rebuild ownership evidence; inspect manually before retrying a conflicting rebuild"
            );
        }
    }

    Ok(())
}

#[cfg(feature = "sqlite")]
struct OwnedSqliteApplication<'a> {
    plan: &'a OwnedPlannedMigration,
    keeper_options: Option<&'a std::sync::Arc<sqlx::sqlite::SqliteConnectOptions>>,
}

#[cfg(feature = "sqlite")]
async fn apply_sqlite_migration_statements_transactionally<S>(
    pool: &sqlx::SqlitePool,
    version: &str,
    description: &str,
    statements: &[S],
    metadata: Option<&MigrationApplicationMetadata>,
    record_history: bool,
    owned: Option<OwnedSqliteApplication<'_>>,
) -> Result<Option<super::AppliedMigrationReport>, RuntimeMigrationError>
where
    S: AsRef<str>,
{
    super::ensure_sql_write_allowed()?;

    // Runtime preparation only diagnoses unproven rewrite tables; live-DDL
    // preflight independently refuses reserved-name collisions without mutation.
    let live_unique = statements
        .iter()
        .any(|sql| super::migrations::sqlite_unique_rebuild::directive(sql.as_ref()).is_some());
    let keeper_options = owned
        .as_ref()
        .and_then(|application| application.keeper_options);
    let owned = owned.map(|application| application.plan);
    let text_key_plan = owned.filter(|plan| plan.sqlite_text_primary_key_table().is_some());
    let mut lease = super::sqlite_write_lease::SqliteWriteLease::acquire(pool).await?;
    // A caller can replace a pool's connection options. Prove keeper
    // coverage after acquiring the lease, using the original options identity.
    if text_key_plan.is_some()
        && !keeper_options
            .is_some_and(|options| std::sync::Arc::ptr_eq(options, &pool.connect_options()))
    {
        // SQLite reports an empty filename for memory and temporary databases.
        // Discarding their last connection after cancellation would erase them.
        let databases: Vec<(i64, String, String)> = sqlx::query_as("PRAGMA database_list")
            .fetch_all(lease.connection_mut())
            .await?;
        if !databases
            .iter()
            .any(|(_, name, file)| name == "main" && !file.is_empty())
        {
            return Err(sqlx::Error::Protocol(
                "SQLite memory pool has no ORM-owned keeper for primary-key tightening".into(),
            )
            .into());
        }
    }
    if text_key_plan.is_some() {
        // Check the rebuild lease before FK suspension. The host must fence
        // journal-mode changes by other connections through migration cleanup.
        let journal: String = sqlx::query_scalar("PRAGMA main.journal_mode")
            .fetch_one(lease.connection_mut())
            .await?;
        if journal.eq_ignore_ascii_case("off") {
            return Err(sqlx::Error::Protocol(
                "SQLite primary-key tightening refuses journal_mode=OFF".into(),
            )
            .into());
        }
    }
    let suspend_foreign_keys = statements.iter().any(|statement| {
        super::migrations::sqlite_unique_rebuild::directive(statement.as_ref()).is_some()
            || statement
                .as_ref()
                .trim()
                .eq_ignore_ascii_case("PRAGMA foreign_keys = OFF")
    });

    let restore_foreign_keys: i64 = if live_unique {
        sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(lease.connection_mut())
            .await?
    } else {
        1
    };

    // From here on the lease restores enforcement before the connection is available again,
    // also when another writer holds the lock past the busy timeout.
    if suspend_foreign_keys {
        lease.suspend_foreign_keys(restore_foreign_keys).await?;
    }

    let begun = lease.begin().await;
    if begun.is_err() {
        // `map(drop)` ends the borrow of the lease; a `match` would keep it.
        let error = begun.map(drop).expect_err("checked above");
        lease.finish_failed_begin().await;
        return Err(error.into());
    }
    let mut tx = begun?;
    let migration_result = async {
        if let Some(plan) = owned {
            let current = super::migrations::introspect_owned_sqlite_connection(&mut tx).await?;
            plan.check_baseline(&current)?;
            if plan.sqlite_column_drop().is_none() {
                validate_owned_sqlite_rebuild_plan(&mut tx, plan).await?;
            }
        }

        let column_drop = if let Some((table, column)) = owned.and_then(OwnedPlannedMigration::sqlite_column_drop) {
            let [statement] = statements else {
                return Err(sqlx::Error::Protocol("invalid isolated SQLite column drop plan".into()).into());
            };
            let drop = super::migrations::sqlite_unique_rebuild::column_drop::prepare(
                &mut tx, table, column, statement.as_ref(),
            ).await.map_err(sqlx::Error::from)?;
            ensure_sqlite_migration_history(&mut tx).await?;
            Some(drop)
        } else {
            None
        };

        if text_key_plan.is_some() {
            use super::migrations::sqlite_unique_rebuild::{other_schema_objects, unsupported};
            // History is written with FK enforcement suspended. Refuse
            // shadow objects and history objects an upgrade could affect.
            let unsafe_history: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema)
                     OR EXISTS(SELECT 1 FROM main.sqlite_schema
                               WHERE tbl_name=?1 COLLATE NOCASE
                                 AND type='trigger')
                     OR EXISTS(SELECT 1 FROM main.sqlite_schema
                               WHERE name=?1 COLLATE NOCASE AND (name<>?1 OR type<>'table'))
                     OR EXISTS(
                         SELECT 1 FROM main.sqlite_schema AS history
                         WHERE history.name=?1 AND history.type='table'
                           AND (SELECT count(*) = 1 AND min(origin) = 'pk'
                                FROM pragma_index_list(history.name, 'main')) IS NOT TRUE
                     )",
            )
            .bind(MIGRATION_HISTORY_TABLE)
            .fetch_one(&mut *tx)
            .await?;
            if unsafe_history {
                return Err(unsupported().into());
            }
            let catalog = other_schema_objects(&mut tx, MIGRATION_HISTORY_TABLE).await?;
            ensure_sqlite_migration_history(&mut tx).await?;
            if other_schema_objects(&mut tx, MIGRATION_HISTORY_TABLE).await? != catalog {
                return Err(unsupported().into());
            }
        }

        if let Some(plan) = owned {
            let recorded: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {MIGRATION_HISTORY_TABLE} WHERE version = ?"))
                .bind(version).fetch_one(&mut *tx).await?;
            if let Some(report) = plan.recorded_version_report(recorded != 0)? { return Ok(Some(report)); }
            // Controlled rebuilds must not erase host triggers, views, or reserved collision tables.
            if suspend_foreign_keys {
                for table in plan.ownership().tables() {
                    let temp_name = format!("__graphql_orm_{table}_new");
                    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?")
                        .bind(temp_name).fetch_one(&mut *tx).await?;
                    if exists != 0 { return Err(sqlx::Error::Protocol("owned rebuild temporary table collision".into()).into()); }
                }
            }
        }

        let mut unique_rebuilds =
            super::migrations::sqlite_unique_rebuild::prepare_all(&mut tx, statements, owned.is_some()).await?;

        let fk_check_plan = if suspend_foreign_keys {
            Some(
                super::migrations::sqlite_unique_rebuild::plan_foreign_key_check_scope(
                    &mut tx,
                    statements,
                    &unique_rebuilds,
                    owned.and_then(OwnedPlannedMigration::sqlite_column_drop).map(|(table, _)| table),
                )
                .await?,
            )
        } else {
            None
        };

        // A legacy rebuild must retain host triggers as well as modeled indexes.
        // Owned plans continue to reject unmodeled triggers before this point.
        let mut preserved_triggers = Vec::new();
        if suspend_foreign_keys {
            let triggers: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT tbl_name, name, sql FROM sqlite_master WHERE type='trigger' AND sql IS NOT NULL",
            ).fetch_all(&mut *tx).await?;
            for (table, name, sql) in triggers {
                let managed_name = super::migrations::append_only_name(&table);
                let managed = (name == format!("{managed_name}_update")
                    && super::migrations::sqlite_append_only_trigger_matches(&sql, &name, &table, "update"))
                    || (name == format!("{managed_name}_delete")
                        && (super::migrations::sqlite_append_only_trigger_matches(&sql, &name, &table, "delete")
                            || super::migrations::sqlite_retention_delete_trigger_matches(&sql, &name, &table)));
                // The target rebuild owns canonical ORM enforcement triggers,
                // including intentional removal or retention-policy changes.
                if managed { continue; }
                let drop = format!("DROP TABLE {}", super::DatabaseBackend::Sqlite.render_identifier_path(&table));
                if statements.iter().any(|statement| statement.as_ref().trim() == drop) {
                    preserved_triggers.push((name, sql));
                }
            }
        }

        for (index, statement) in statements.iter().enumerate() {
            if let Some(drop) = &column_drop {
                drop.apply(&mut tx, statement.as_ref()).await?;
                continue;
            }
            if let Some(rebuild) = unique_rebuilds.remove(&index) {
                rebuild.apply(&mut tx).await.map_err(|error| {
                    if error.as_database_error().is_some_and(|error| error.is_unique_violation()) {
                        sanitize_migration_constraint_error(error)
                    } else { super::migrations::sqlite_unique_rebuild::unsupported() }
                })?;
                continue;
            }
            let statement = statement.as_ref().trim();
            if statement.is_empty()
                || statement == "PRAGMA foreign_keys = OFF"
                || statement == "PRAGMA foreign_keys = ON"
            {
                continue;
            }
            sqlx::query(statement).execute(&mut *tx).await.map_err(sanitize_migration_constraint_error)?;
        }

        // The plan leaves out the shared context when it was usable at planning
        // time. Never commit purge triggers over one that is gone or changed.
        if metadata.is_some()
            && statements
                .iter()
                .any(|sql| super::migrations::sqlite_uses_retention_context(sql.as_ref()))
            && !super::migrations::sqlite_retention_context_is_valid(&mut tx).await?
        {
            return Err(sqlx::Error::Protocol(
                "SQLite table __graphql_orm_retention_context is missing or changed since the migration was planned; plan it again".into(),
            )
            .into());
        }

        for (name, sql) in preserved_triggers {
            let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name=?")
                .bind(name).fetch_one(&mut *tx).await?;
            if exists == 0 {
                sqlx::query(&sql).execute(&mut *tx).await?;
            }
        }

        if text_key_plan.is_some() && record_history {
            insert_sqlite_history_row(&mut tx, version, description, metadata, true).await?;
        }
        if let Some((ref fk_scope, ref pre_incoming)) = fk_check_plan {
            super::migrations::sqlite_unique_rebuild::verify_foreign_keys(
                &mut tx,
                fk_scope,
                pre_incoming,
                version,
            )
            .await?;
        }

        if let Some(plan) = text_key_plan {
            let current = super::migrations::introspect_owned_sqlite_connection(&mut tx).await?;
            plan.check_sqlite_text_primary_key_target(&current)?;
        }
        if text_key_plan.is_none() && record_history {
            insert_sqlite_history_row(&mut tx, version, description, metadata, false).await?;
        }

        Ok::<_, RuntimeMigrationError>(None)
    }
    .await;

    let (final_result, clean) = super::sqlite_write_lease::finish_sqlx_transaction(
        tx,
        migration_result,
        RuntimeMigrationError::from,
    )
    .await;
    let restored = lease.finish(clean).await;
    if suspend_foreign_keys && !restored && final_result.is_ok() {
        return Err(sqlx::Error::Protocol("SQLite FK enforcement was not restored".into()).into());
    }

    final_result
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn sanitize_migration_constraint_error(error: sqlx::Error) -> sqlx::Error {
    if error
        .as_database_error()
        .is_some_and(|error| error.is_unique_violation())
    {
        sqlx::Error::Protocol("Migration refused: existing rows violate a unique constraint".into())
    } else {
        error
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn runtime_error_to_legacy(error: RuntimeMigrationError) -> sqlx::Error {
    match error {
        RuntimeMigrationError::Database(error) => error,
        RuntimeMigrationError::Diagnostics(error) => sqlx::Error::Protocol(error.to_string()),
    }
}

#[cfg(feature = "sqlite")]
pub(super) async fn apply_owned_sqlite_migration(
    pool: &sqlx::SqlitePool,
    plan: &OwnedPlannedMigration,
    options: &super::ApplyOptions,
    keeper_options: Option<&std::sync::Arc<sqlx::sqlite::SqliteConnectOptions>>,
) -> Result<super::AppliedMigrationReport, RuntimeMigrationError> {
    let current = super::migrations::introspect_owned_sqlite_schema(pool).await?;
    plan.check_baseline(&current)?;
    if plan.sqlite_column_drop().is_none() && plan.sqlite_text_primary_key_table().is_none() {
        super::migrations::sqlite_unique_rebuild::preflight(pool, plan.statements()).await?;
        ensure_sqlite_migration_history_table(pool).await?;
    }
    let metadata = plan.application_metadata();
    if let Some(report) = apply_sqlite_migration_statements_transactionally(
        pool,
        plan.version(),
        plan.description(),
        plan.statements(),
        Some(&metadata),
        options.record_history,
        Some(OwnedSqliteApplication {
            plan,
            keeper_options,
        }),
    )
    .await?
    {
        return Ok(report);
    }
    Ok(super::AppliedMigrationReport {
        version: plan.version().into(),
        dry_run: false,
        statements_applied: plan.statements().len(),
        already_applied: false,
    })
}

#[cfg(feature = "postgres")]
pub(super) async fn apply_owned_postgres_migration(
    pool: &sqlx::PgPool,
    plan: &OwnedPlannedMigration,
    options: &super::ApplyOptions,
) -> Result<super::AppliedMigrationReport, RuntimeMigrationError> {
    let current = super::migrations::introspect_owned_postgres_schema(pool).await?;
    plan.check_baseline(&current)?;
    ensure_postgres_migration_history_table(pool).await?;
    let metadata = plan.application_metadata();
    if let Some(report) = apply_postgres_migration_statements_transactionally(
        pool,
        plan.version(),
        plan.description(),
        plan.statements(),
        Some(&metadata),
        options.record_history,
        Some(plan),
    )
    .await?
    {
        return Ok(report);
    }
    Ok(super::AppliedMigrationReport {
        version: plan.version().into(),
        dry_run: false,
        statements_applied: plan.statements().len(),
        already_applied: false,
    })
}

#[cfg(feature = "sqlite")]
async fn insert_sqlite_history_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    version: &str,
    description: &str,
    metadata: Option<&MigrationApplicationMetadata>,
    scoped: bool,
) -> crate::Result<()> {
    let conflict = if scoped { " OR ABORT" } else { "" };
    let result = sqlx::query(&format!(
        "INSERT{conflict} INTO {} (
            version, description, backend, graphql_orm_version, source_schema_hash,
            target_schema_hash, plan_hash, policy
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        MIGRATION_HISTORY_TABLE
    ))
    .bind(version)
    .bind(description)
    .bind(metadata.map(|metadata| metadata.backend))
    .bind(metadata.map(|metadata| metadata.graphql_orm_version))
    .bind(metadata.and_then(|metadata| metadata.source_schema_hash.as_deref()))
    .bind(metadata.map(|metadata| metadata.target_schema_hash.as_str()))
    .bind(metadata.map(|metadata| metadata.plan_hash.as_str()))
    .bind(metadata.map(|metadata| metadata.policy.as_str()))
    .execute(&mut **tx)
    .await?;
    if scoped && result.rows_affected() != 1 {
        return Err(invalid_migration_history(
            "expected exactly one inserted row",
        ));
    }
    Ok(())
}

#[cfg(feature = "postgres")]
async fn apply_postgres_migration_statements_transactionally<S>(
    pool: &sqlx::PgPool,
    version: &str,
    description: &str,
    statements: &[S],
    metadata: Option<&MigrationApplicationMetadata>,
    record_history: bool,
    owned: Option<&OwnedPlannedMigration>,
) -> Result<Option<super::AppliedMigrationReport>, RuntimeMigrationError>
where
    S: AsRef<str>,
{
    super::ensure_sql_write_allowed()?;
    let mut tx = pool.begin().await?;
    if let Some(plan) = owned {
        // Cooperative migration serialization plus table locks keep catalog validation
        // and DDL on this pinned transaction. Hosts fence non-ORM external DDL.
        sqlx::query("SELECT pg_catalog.pg_advisory_xact_lock(718644299020133922)")
            .execute(&mut *tx)
            .await?;
        // This transaction is the migration's own. Its catalog reads are
        // still pure and fully qualified, so they change no session or
        // transaction state.
        let mut existing = Vec::new();
        for table in plan.ownership().tables() {
            let row: Option<(bool,)> = sqlx::query_as(
                "SELECT c.relrowsecurity OR c.relforcerowsecurity FROM pg_catalog.pg_class c
                 JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
                 WHERE n.nspname OPERATOR(pg_catalog.=) pg_catalog.current_schema()
                   AND c.relname::pg_catalog.text OPERATOR(pg_catalog.=) $1::pg_catalog.text
                   AND c.relkind OPERATOR(pg_catalog.=) 'r'::pg_catalog.\"char\"",
            )
            .bind(table)
            .fetch_optional(&mut *tx)
            .await?;
            if row.is_some() {
                existing.push(table);
            }
        }
        for table in existing {
            let identifier = table.replace('"', "\"\"");
            sqlx::query(&format!(
                "LOCK TABLE \"{identifier}\" IN ACCESS EXCLUSIVE MODE"
            ))
            .execute(&mut *tx)
            .await?;
        }
        let current = super::migrations::introspect_owned_postgres_connection(&mut tx).await?;
        plan.check_baseline(&current)?;
        validate_owned_postgres_plan(&mut tx, plan).await?;
        let recorded: i64 = sqlx::query_scalar(&format!(
            "SELECT pg_catalog.count(*) FROM {MIGRATION_HISTORY_TABLE} WHERE version::pg_catalog.text OPERATOR(pg_catalog.=) $1::pg_catalog.text"
        ))
        .bind(version)
        .fetch_one(&mut *tx)
        .await?;
        if let Some(report) = plan.recorded_version_report(recorded != 0)? {
            tx.commit().await?;
            return Ok(Some(report));
        }
    }

    for statement in statements {
        let statement = statement.as_ref().trim();
        if statement.is_empty() {
            continue;
        }
        sqlx::query(statement)
            .execute(&mut *tx)
            .await
            .map_err(sanitize_migration_constraint_error)?;
    }

    if record_history {
        insert_postgres_history_row(&mut tx, version, description, metadata).await?;
    }

    tx.commit().await?;
    Ok(None)
}

#[cfg(feature = "postgres")]
async fn insert_postgres_history_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    version: &str,
    description: &str,
    metadata: Option<&MigrationApplicationMetadata>,
) -> crate::Result<()> {
    sqlx::query(&format!(
        "INSERT INTO {} (
            version, description, backend, graphql_orm_version, source_schema_hash,
            target_schema_hash, plan_hash, policy
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        MIGRATION_HISTORY_TABLE
    ))
    .bind(version)
    .bind(description)
    .bind(metadata.map(|metadata| metadata.backend))
    .bind(metadata.map(|metadata| metadata.graphql_orm_version))
    .bind(metadata.and_then(|metadata| metadata.source_schema_hash.as_deref()))
    .bind(metadata.map(|metadata| metadata.target_schema_hash.as_str()))
    .bind(metadata.map(|metadata| metadata.plan_hash.as_str()))
    .bind(metadata.map(|metadata| metadata.policy.as_str()))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Execute a bound statement on the pool and return the backend's write result.
/// Counts one executed query for the query counter and propagates the backend's
/// error.
pub async fn execute_with_binds<B: WriteBackend>(
    sql: &str,
    values: &[SqlValue],
    pool: &B::Pool,
) -> crate::Result<B::WriteResult> {
    record_executed_query();
    B::execute_with_binds(pool, sql, values).await
}

/// Execute a bound statement through an ORM-owned driver-neutral transaction.
pub async fn execute_in_transaction<B: WriteBackend>(
    transaction: &mut B::Transaction<'_>,
    sql: &str,
    values: &[SqlValue],
) -> crate::Result<B::WriteResult> {
    record_executed_query();
    B::execute_in_transaction(transaction, sql, values).await
}

/// Fetch rows through an ORM-owned driver-neutral transaction.
pub async fn fetch_rows_in_transaction<B: WriteBackend>(
    transaction: &mut B::Transaction<'_>,
    sql: &str,
    values: &[SqlValue],
) -> crate::Result<Vec<B::Row>> {
    record_executed_query();
    B::fetch_rows_in_transaction(transaction, sql, values).await
}

/// Fetch every row a bound statement returns from the pool, counting one executed
/// query. Propagates the backend's error.
pub async fn fetch_rows<B: OrmBackend>(
    pool: &B::Pool,
    sql: &str,
    values: &[SqlValue],
) -> crate::Result<Vec<B::Row>> {
    record_executed_query();
    B::fetch_rows(pool, sql, values).await
}

/// Like [`fetch_rows`], but `auth`, when set, is applied as the database
/// authorization context for the read. Counts one executed query and propagates
/// the backend's error, including a failure to establish the context.
pub async fn fetch_rows_with_auth<B: OrmBackend>(
    pool: &B::Pool,
    sql: &str,
    values: &[SqlValue],
    auth: Option<&DbAuthContext>,
) -> crate::Result<Vec<B::Row>> {
    record_executed_query();
    B::fetch_rows_with_auth(pool, sql, values, auth).await
}

/// Fetch the rows of two bound statements in one call. `auth`, when set, is applied
/// as the database authorization context for both reads. Counts two executed
/// queries and propagates the backend's error.
pub async fn fetch_rows_pair_with_auth<B: OrmBackend>(
    pool: &B::Pool,
    first_sql: &str,
    first_values: &[SqlValue],
    second_sql: &str,
    second_values: &[SqlValue],
    auth: Option<&DbAuthContext>,
) -> crate::Result<(Vec<B::Row>, Vec<B::Row>)> {
    record_executed_query();
    record_executed_query();
    B::fetch_rows_pair_with_auth(
        pool,
        first_sql,
        first_values,
        second_sql,
        second_values,
        auth,
    )
    .await
}

/// Run an admitted read in one transaction carrying `auth`; see
/// [`OrmBackend::fetch_rows_admitted_with_auth`].
#[allow(clippy::type_complexity)]
pub(crate) async fn fetch_rows_admitted_with_auth<B: OrmBackend>(
    pool: &B::Pool,
    prelude: &[&str],
    admission: (&str, &[SqlValue]),
    reads: &[(&str, &[SqlValue])],
    auth: Option<&DbAuthContext>,
) -> crate::Result<Option<crate::Result<Vec<Vec<B::Row>>>>> {
    for _ in 0..prelude.len() + 1 + reads.len() {
        record_executed_query();
    }
    B::fetch_rows_admitted_with_auth(pool, prelude, admission, reads, auth).await
}

/// Execute a bound statement on a caller-supplied SQLx executor (a pool, a
/// connection or a transaction) and return the backend's query result. Unlike the
/// pool-level helpers it does not count an executed query. Propagates the backend's
/// error.
pub async fn execute_with_binds_on<'e, B, E>(
    executor: E,
    sql: &str,
    values: &[SqlValue],
) -> crate::Result<B::QueryResult>
where
    B: SqlxBackend,
    E: sqlx::Executor<'e, Database = B::Database> + Send + 'e,
{
    B::execute_with_binds_on(executor, sql.to_string(), values.to_vec()).await
}

/// Apply `auth` to an open SQLx transaction so the statements that follow run
/// under that database authorization context. `None` applies none, and backends
/// without transaction-local authorization state do nothing. Propagates the
/// backend's error.
pub async fn apply_db_auth_context_to_transaction<B: SqlxBackend>(
    tx: &mut sqlx::Transaction<'_, B::Database>,
    auth: Option<&DbAuthContext>,
) -> crate::Result<()> {
    B::apply_auth_context_to_transaction(tx, auth).await
}

/// Fetch every row a bound statement returns on a caller-supplied SQLx executor (a
/// pool, a connection or a transaction). It does not count an executed query.
/// Propagates the backend's error.
pub async fn fetch_rows_on<'e, B, E>(
    executor: E,
    sql: &str,
    values: &[SqlValue],
) -> crate::Result<Vec<B::Row>>
where
    B: SqlxBackend,
    E: sqlx::Executor<'e, Database = B::Database> + Send + 'e,
{
    B::fetch_rows_on(executor, sql.to_string(), values.to_vec()).await
}

trait MigrationPlanHashExt {
    fn stable_hash(&self) -> String;
}

impl MigrationPlanHashExt for super::MigrationPlan {
    fn stable_hash(&self) -> String {
        let mut canonical = format!("{:?}\n", self.backend);
        for step in &self.steps {
            canonical.push_str(&format!("{step:?}\n"));
        }
        for statement in &self.statements {
            canonical.push_str(statement);
            canonical.push('\n');
        }
        format!("{:016x}", fnv1a64(canonical.as_bytes()))
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(feature = "sqlite")]
pub(super) async fn validate_owned_sqlite_plan(
    connection: &mut sqlx::SqliteConnection,
    plan: &OwnedPlannedMigration,
) -> Result<(), RuntimeMigrationError> {
    use super::migrations::sqlite_unique_rebuild::column_drop::{DropError, prepare};
    use super::runtime_migration::{
        RuntimeMigrationDiagnostic, RuntimeMigrationDiagnosticCode, RuntimeMigrationDiagnostics,
    };

    if let Some((table, column)) = plan.sqlite_column_drop() {
        let [statement] = plan.statements() else {
            return Err(
                sqlx::Error::Protocol("invalid isolated SQLite column drop plan".into()).into(),
            );
        };
        return prepare(connection, table, column, statement)
            .await
            .map(|_| ())
            .map_err(|error| match error {
                DropError::Refused { subject, .. } => {
                    RuntimeMigrationDiagnostics(vec![RuntimeMigrationDiagnostic {
                        code: RuntimeMigrationDiagnosticCode::InvalidPhysicalContract,
                        collection: None,
                        subject: Some(subject),
                    }])
                    .into()
                }
                DropError::Database(error) => error.into(),
            });
    }
    validate_owned_sqlite_rebuild_plan(connection, plan).await
}

#[cfg(feature = "sqlite")]
async fn validate_owned_sqlite_rebuild_plan(
    connection: &mut sqlx::SqliteConnection,
    plan: &OwnedPlannedMigration,
) -> Result<(), RuntimeMigrationError> {
    super::owned_foreign_keys::validate_sqlite(connection, plan.ownership()).await?;
    use super::runtime_migration::{RuntimeMigrationDiagnosticCode, rejection};
    use sqlx::Row;
    // The canonical index model has no expression or collation storage. Never
    // silently replace a managed index after lossy catalog interpretation,
    // unless the plan explicitly replaces that reviewed index.
    let explicitly_replaced = |table: &str, name: &str| {
        let has_drop = plan.steps().iter().any(|step| {
            matches!(
                step.step(),
                super::owned_schema::OwnedMigrationStep::DropIndex { table_name, index_name }
                    if table_name.eq_ignore_ascii_case(table)
                        && index_name.eq_ignore_ascii_case(name)
            )
        });
        let has_create = plan.steps().iter().any(|step| {
            matches!(
                step.step(),
                super::owned_schema::OwnedMigrationStep::CreateIndex { table_name, index }
                    if table_name.eq_ignore_ascii_case(table)
                        && index.name.eq_ignore_ascii_case(name)
            )
        });
        has_drop && has_create
    };
    for table in plan.ownership().tables() {
        let indexes = sqlx::query("SELECT name, partial FROM pragma_index_list(?)")
            .bind(table)
            .fetch_all(&mut *connection)
            .await?;
        for index in indexes {
            let name: String = index.try_get("name")?;
            if explicitly_replaced(table, &name) {
                continue;
            }
            let members = sqlx::query("SELECT cid, coll FROM pragma_index_xinfo(?) WHERE key = 1")
                .bind(&name)
                .fetch_all(&mut *connection)
                .await?;
            if members.iter().any(|member| {
                member.try_get::<i64, _>("cid").is_ok_and(|cid| cid < 0)
                    || member
                        .try_get::<String, _>("coll")
                        .is_ok_and(|coll| !coll.eq_ignore_ascii_case("BINARY"))
            }) {
                return Err(
                    rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into(),
                );
            }
            if index.try_get::<i64, _>("partial")? != 0 {
                let sql: String = sqlx::query_scalar(
                    "SELECT sql FROM sqlite_master WHERE type='index' AND name=?",
                )
                .bind(&name)
                .fetch_one(&mut *connection)
                .await?;
                let recognized = super::migrations::sqlite_unique_rebuild::index_filter(&sql)
                    .and_then(|expression| {
                        super::migrations::parse_closed_set_index_predicate(
                            super::DatabaseBackend::Sqlite,
                            expression,
                        )
                    });
                if recognized.is_none() {
                    return Err(
                        rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into(),
                    );
                }
            }
        }
    }
    if plan
        .statements()
        .iter()
        .any(|sql| sql == super::migrations::SQLITE_CREATE_RETENTION_CONTEXT_SQL)
    {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='__graphql_orm_retention_context')")
            .fetch_one(&mut *connection).await?;
        if exists {
            // This shared infrastructure may serve unowned append-only tables.
            // The legacy repair/drop operation cannot prove bounded ownership,
            // and a new table must not adopt a context that is not usable or
            // that appeared after planning. A usable one is not created again.
            return Err(rejection(RuntimeMigrationDiagnosticCode::OwnershipMismatch).into());
        }
    }
    let rebuilt = plan.rebuilt_sqlite_tables().collect::<Vec<_>>();
    if !rebuilt.is_empty() {
        // Without a SQL view-dependency IR, preserving arbitrary view definitions
        // cannot be proven through a drop/rebuild. Reject conservatively.
        let views: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'view'")
                .fetch_one(&mut *connection)
                .await?;
        if views != 0 {
            return Err(rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into());
        }
    }
    for table in rebuilt {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = ?",
        )
        .bind(table)
        .fetch_all(&mut *connection)
        .await?;
        let current =
            super::migrations::introspect_owned_sqlite_connection(&mut *connection).await?;
        let canonical_append_only = current
            .tables()
            .iter()
            .find(|t| t.table_name() == table)
            .is_some_and(|t| t.append_only());
        let name = super::migrations::append_only_name(table);
        if rows.iter().any(|(trigger,)| {
            !canonical_append_only
                || (*trigger != format!("{name}_update") && *trigger != format!("{name}_delete"))
        }) {
            return Err(rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into());
        }
        let collision: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?")
                .bind(format!("__graphql_orm_{table}_new"))
                .fetch_one(&mut *connection)
                .await?;
        if collision != 0 {
            return Err(rejection(RuntimeMigrationDiagnosticCode::OwnershipMismatch).into());
        }
    }
    Ok(())
}
/// Refuse an owned PostgreSQL plan whose tables carry constraints, indexes or
/// row security the owned planner does not model.
///
/// Runs on the migration's transaction. Every read is pure and fully
/// qualified, and no nested transaction is opened, so dropping the future
/// cannot affect that transaction. A partial index is accepted only when it
/// binds nothing outside `pg_catalog`
/// ([`POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS`]) and its rendering is the
/// closed-set form.
///
/// [`POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS`]: super::migrations::POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS
#[cfg(feature = "postgres")]
pub(super) async fn validate_owned_postgres_plan(
    connection: &mut sqlx::PgConnection,
    plan: &OwnedPlannedMigration,
) -> Result<(), RuntimeMigrationError> {
    use super::runtime_migration::{RuntimeMigrationDiagnosticCode, rejection};
    super::owned_foreign_keys::validate_postgres(connection, plan.ownership()).await?;
    let index_sql = format!(
        "SELECT ix.indexprs IS NOT NULL, am.amname::pg_catalog.text,
                pg_catalog.pg_get_expr(ix.indpred, ix.indrelid),
                {catalog_only},
                {unmodeled_key_options}
                OR ix.indnatts OPERATOR(pg_catalog.<>) ix.indnkeyatts OR i.reloptions IS NOT NULL
         FROM pg_catalog.pg_class t
         JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) t.relnamespace
         JOIN pg_catalog.pg_index ix ON ix.indrelid OPERATOR(pg_catalog.=) t.oid
         JOIN pg_catalog.pg_class i ON i.oid OPERATOR(pg_catalog.=) ix.indexrelid
         JOIN pg_catalog.pg_am am ON am.oid OPERATOR(pg_catalog.=) i.relam
         WHERE n.nspname OPERATOR(pg_catalog.=) pg_catalog.current_schema()
           AND t.relname::pg_catalog.text OPERATOR(pg_catalog.=) $1::pg_catalog.text",
        catalog_only = super::migrations::POSTGRES_INDEX_USES_ONLY_CATALOG_OBJECTS,
        unmodeled_key_options = super::migrations::POSTGRES_INDEX_HAS_UNMODELED_KEY_OPTIONS,
    );
    for table in plan.ownership().tables() {
        let indexes: Vec<(bool, String, Option<String>, bool, bool)> = sqlx::query_as(&index_sql)
            .bind(table)
            .fetch_all(&mut *connection)
            .await?;
        for (expression, method, predicate, catalog_only, unsupported_storage) in indexes {
            if expression
                || !matches!(method.as_str(), "btree" | "gist")
                || unsupported_storage
                || (predicate.is_some() && !catalog_only)
                || predicate.as_deref().is_some_and(|predicate| {
                    super::migrations::parse_closed_set_index_predicate(
                        super::DatabaseBackend::Postgres,
                        predicate,
                    )
                    .is_none()
                })
            {
                return Err(
                    rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into(),
                );
            }
        }
    }
    let protected: Vec<(String,)> = sqlx::query_as(
        "SELECT c.relname::pg_catalog.text FROM pg_catalog.pg_class c
         JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace
         WHERE n.nspname OPERATOR(pg_catalog.=) pg_catalog.current_schema()
           AND c.relkind OPERATOR(pg_catalog.=) 'r'::pg_catalog.\"char\"
           AND (c.relrowsecurity OR c.relforcerowsecurity
                OR EXISTS(SELECT 1 FROM pg_catalog.pg_policy p WHERE p.polrelid OPERATOR(pg_catalog.=) c.oid))",
    )
    .fetch_all(&mut *connection)
    .await?;
    if protected
        .iter()
        .any(|(table,)| plan.changes_protected_rls_structure(table))
    {
        return Err(rejection(RuntimeMigrationDiagnosticCode::InvalidPhysicalContract).into());
    }
    Ok(())
}

#[cfg(all(test, feature = "sqlite"))]
mod sqlite_migration_connection_tests {
    use super::super::sqlite_write_lease::SqliteWriteLease;

    #[tokio::test]
    async fn scoped_history_insert_aborts_conflicts_instead_of_replacing_or_ignoring() {
        for policy in ["REPLACE", "IGNORE"] {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .unwrap();
            sqlx::raw_sql(&format!(
                "CREATE TABLE __graphql_orm_migrations (
                    version TEXT PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                    description TEXT NOT NULL UNIQUE ON CONFLICT {policy}
                 );
                 INSERT INTO __graphql_orm_migrations (version, description) VALUES ('prior', 'same');"
            ))
            .execute(&pool)
            .await
            .unwrap();
            let mut tx = pool.begin().await.unwrap();
            super::ensure_sqlite_migration_history(&mut tx)
                .await
                .unwrap();
            let error = super::insert_sqlite_history_row(&mut tx, "new", "same", None, true)
                .await
                .unwrap_err();
            assert!(
                error
                    .as_database_error()
                    .is_some_and(|error| error.is_unique_violation()),
                "{policy}: {error}"
            );
            let versions: Vec<String> =
                sqlx::query_scalar("SELECT version FROM __graphql_orm_migrations")
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(versions, ["prior"], "{policy}");
            tx.rollback().await.unwrap();
        }
    }

    #[tokio::test]
    async fn canceled_fk_suspension_preserves_owned_memory_and_file_databases() {
        use crate::{db::Database, graphql::orm::SqliteBackend};

        for url in ["sqlite::memory:", "sqlite:file:?mode=memory&cache=shared"] {
            let db = Database::<SqliteBackend>::connect_sqlite(url)
                .await
                .unwrap();
            assert_canceled_fk_suspension_preserves_rows(db.pool()).await;
            db.pool().close().await;
        }

        let nul_name = Database::<SqliteBackend>::connect_sqlite(
            "sqlite:file:%00hidden?mode=memory&cache=shared",
        )
        .await;
        assert!(matches!(nul_name, Err(sqlx::Error::Protocol(message)) if message.contains("NUL")));

        let path = std::env::temp_dir().join(format!(
            "graphql-orm-canceled-rebuild-{}.sqlite",
            crate::uuid::Uuid::new_v4()
        ));
        let url = format!("sqlite://{}?mode=rwc", path.display());
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        let db = Database::<SqliteBackend>::new(pool);
        assert_canceled_fk_suspension_preserves_rows(db.pool()).await;
        db.pool().close().await;
        std::fs::remove_file(path).unwrap();
    }

    async fn assert_canceled_fk_suspension_preserves_rows(pool: &sqlx::SqlitePool) {
        sqlx::raw_sql(
            "CREATE TABLE parent (id TEXT PRIMARY KEY);
             CREATE TABLE child (parent_id TEXT REFERENCES parent(id) ON DELETE CASCADE);
             INSERT INTO parent VALUES ('kept');
             INSERT INTO child VALUES ('kept');",
        )
        .execute(pool)
        .await
        .unwrap();
        let (staged_tx, staged_rx) = tokio::sync::oneshot::channel();
        let task_pool = pool.clone();
        let task = tokio::spawn(async move {
            let mut lease = SqliteWriteLease::acquire(&task_pool).await.unwrap();
            lease.suspend_foreign_keys(1).await.unwrap();
            let mut tx = lease.begin().await.unwrap();
            sqlx::query("CREATE TABLE in_flight (value TEXT)")
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("DELETE FROM parent")
                .execute(&mut *tx)
                .await
                .unwrap();
            staged_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        staged_rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let enabled: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(
            enabled, 1,
            "a canceled migration must not leave enforcement off in the pool"
        );
        assert_eq!(
            sqlx::query_as::<_, (String, String)>(
                "SELECT parent.id, child.parent_id FROM parent JOIN child ON child.parent_id=parent.id",
            )
            .fetch_one(pool)
            .await
            .unwrap(),
            ("kept".into(), "kept".into()),
        );
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name='in_flight')",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        );
        assert!(
            sqlx::query("INSERT INTO child VALUES ('missing')")
                .execute(pool)
                .await
                .unwrap_err()
                .as_database_error()
                .is_some_and(|error| error.is_foreign_key_violation())
        );
    }
}
