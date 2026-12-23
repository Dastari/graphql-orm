use super::diff::diff_schema_views_with_settings;
use super::preflight::{lossless_type_widening, postgres_types_equivalent};
use super::render::{
    NewTableAppendOnly, migration_step_table_name, refused_step_sql, render_create_table_step,
    render_migration_step_view, render_sqlite_table_rebuild_statements,
    sqlite_requires_table_rebuild, sqlite_unique_rebuild_directive, validate_step_rendering,
};
use crate::graphql::orm::core::{
    MigrationPlan, MigrationRisk, MigrationStep, PlannedMigrationStep, SchemaModel,
    SqliteRetentionContext,
};
use crate::graphql::orm::default_equivalence::DefaultEquivalence;
use crate::graphql::orm::dialect::DatabaseBackend;
use crate::graphql::orm::owned_schema::{
    OwnedMigrationPlan, OwnedMigrationStep, SchemaRef, StepRef,
};

/// Classify without a backend or source schema.
///
/// A type widening must preserve values on every supported backend. Enabling
/// append-only enforcement without retention purge is additive; enabling
/// retention purge is destructive because the prior enforcement state is
/// unknown, and disabling append-only enforcement is always destructive.
/// Database planners and [`PlannedSchemaStage::steps`](crate::graphql::orm::PlannedSchemaStage::steps)
/// classify with their backend and source schema instead.
pub fn classify_migration_step(step: &MigrationStep) -> PlannedMigrationStep {
    let (risk, reason) = classify_migration_step_view(&StepRef::from(step));
    PlannedMigrationStep {
        step: step.clone(),
        risk,
        reason: reason.into(),
    }
}
pub(in crate::graphql::orm) fn classify_migration_step_view(
    step: &StepRef<'_>,
) -> (MigrationRisk, &'static str) {
    classify_migration_step_context(None, step, None)
}

pub(in crate::graphql::orm) fn classify_migration_step_context(
    backend: Option<DatabaseBackend>,
    step: &StepRef<'_>,
    prior_append_only: Option<(bool, bool)>,
) -> (MigrationRisk, &'static str) {
    let (risk, reason) = match step {
        StepRef::EnableExtension { .. } => (
            MigrationRisk::Additive,
            "enables a database extension without changing row data",
        ),
        StepRef::CreateTable(_) => (
            MigrationRisk::Additive,
            "creates a new table without changing existing data",
        ),
        StepRef::DropTable { .. } => (
            MigrationRisk::Destructive,
            "drops an existing table and its data",
        ),
        StepRef::AddColumn { column, .. } if column.nullable || column.default.is_some() => (
            MigrationRisk::Additive,
            "adds a nullable or defaulted column",
        ),
        StepRef::AddColumn { .. } => (
            MigrationRisk::Risky,
            "adds a required column without a default",
        ),
        StepRef::DropColumn { .. } => (
            MigrationRisk::Destructive,
            "drops an existing column and its data",
        ),
        StepRef::AlterColumn { before, after, .. } => {
            let type_changed = !postgres_types_equivalent(&before.sql_type, &after.sql_type);
            // A type change that can lose stored values outranks every other
            // change the same step makes.
            if (before.is_unique && !after.is_unique)
                || (before.is_primary_key && !after.is_primary_key)
            {
                (
                    MigrationRisk::Destructive,
                    "removes column uniqueness or primary-key enforcement",
                )
            } else if type_changed
                && !backend.map_or_else(
                    || {
                        [
                            DatabaseBackend::Postgres,
                            DatabaseBackend::Sqlite,
                            DatabaseBackend::Mssql,
                        ]
                        .into_iter()
                        .all(|backend| {
                            lossless_type_widening(backend, &before.sql_type, &after.sql_type)
                        })
                    },
                    |backend| lossless_type_widening(backend, &before.sql_type, &after.sql_type),
                )
            {
                (
                    MigrationRisk::Destructive,
                    "changes an existing column to a type that may round, truncate, or reject stored values",
                )
            } else if before.nullable && !after.nullable {
                (
                    MigrationRisk::Risky,
                    "tightens nullability on an existing column",
                )
            } else if !type_changed {
                (
                    MigrationRisk::Compatible,
                    "changes column metadata without changing the SQL type",
                )
            } else {
                (
                    MigrationRisk::Risky,
                    "widens an existing column type without losing stored values",
                )
            }
        }
        StepRef::CreateIndex { .. } => (
            MigrationRisk::Additive,
            "creates an index without changing row data",
        ),
        // The step names the index but not whether it is unique, and a unique
        // index is a constraint: every index drop needs the destructive gate.
        StepRef::DropIndex { .. } => (
            MigrationRisk::Destructive,
            "drops an existing index and any uniqueness it enforces",
        ),
        StepRef::CreateSearchIndex { .. } => (
            MigrationRisk::Additive,
            "creates full-text search structures without backfilling row data",
        ),
        StepRef::DropSearchIndex { .. } => {
            (MigrationRisk::Risky, "drops full-text search structures")
        }
        StepRef::AlterSearchIndex { .. } => (
            MigrationRisk::Risky,
            "recreates full-text search structures and requires an explicit rebuild",
        ),
        StepRef::AddForeignKey { .. } => (
            MigrationRisk::Risky,
            "adds a constraint that may reject existing rows",
        ),
        StepRef::DropForeignKey { .. } => (
            MigrationRisk::Destructive,
            "drops an existing referential constraint",
        ),
        // Enforcement without the retention-purge exception is the strictest
        // append-only state, so reaching it never relaxes anything.
        StepRef::SetAppendOnly {
            enabled: true,
            retention_purge: false,
            ..
        } => (
            MigrationRisk::Additive,
            "adds append-only database enforcement that prevents row mutation",
        ),
        // Purge-enabled enforcement adds protection to an unprotected table
        // but relaxes a table that already rejects every delete. Without a
        // known prior state the step fails closed.
        StepRef::SetAppendOnly {
            enabled: true,
            retention_purge: true,
            ..
        } if prior_append_only.is_some_and(|(enabled, purge)| !enabled || purge) => (
            MigrationRisk::Additive,
            "adds append-only database enforcement that admits bounded retention purge",
        ),
        StepRef::SetAppendOnly { enabled: true, .. } => (
            MigrationRisk::Destructive,
            "enables retention purge on append-only enforcement, or has no known prior enforcement state",
        ),
        StepRef::SetAppendOnly { enabled: false, .. } => (
            MigrationRisk::Destructive,
            "removes append-only database enforcement",
        ),
        StepRef::SetCompositeUniques { before, after, .. }
            if before.iter().any(|unique| !after.contains(unique)) =>
        {
            (
                MigrationRisk::Destructive,
                "removes or changes existing composite uniqueness",
            )
        }
        StepRef::SetCompositeUniques { .. } => (
            MigrationRisk::Risky,
            "adds composite uniqueness that may reject existing duplicate rows",
        ),
        StepRef::SetCheckConstraints { before, after, .. }
            if before.iter().any(|constraint| !after.contains(constraint)) =>
        {
            (
                MigrationRisk::Destructive,
                "removes or changes existing same-row check constraints",
            )
        }
        StepRef::SetCheckConstraints { .. } => (
            MigrationRisk::Risky,
            "adds same-row check constraints that may reject existing rows",
        ),
    };

    (risk, reason)
}

pub(in crate::graphql::orm) fn classify_migration_steps_for_backend(
    backend: DatabaseBackend,
    steps: &[MigrationStep],
    current: &SchemaModel,
) -> Vec<PlannedMigrationStep> {
    steps
        .iter()
        .map(|step| {
            let prior = match step {
                MigrationStep::SetAppendOnly { table_name, .. } => current
                    .tables
                    .iter()
                    .find(|t| &t.table_name == table_name)
                    .map(|t| (t.append_only, t.retention_purge)),
                _ => None,
            };
            let (risk, reason) =
                classify_migration_step_context(Some(backend), &StepRef::from(step), prior);
            PlannedMigrationStep {
                step: step.clone(),
                risk,
                reason: reason.into(),
            }
        })
        .collect()
}

/// Classify each step on its own, without a backend or source schema, in order.
/// See [`classify_migration_step`] for the rules; planners that know the backend
/// and live schema classify with that context instead.
pub fn classify_migration_steps(steps: &[MigrationStep]) -> Vec<PlannedMigrationStep> {
    steps.iter().map(classify_migration_step).collect()
}

/// Build a migration plan. An unresolved opaque-index conflict or a step
/// the backend cannot render produces a statement that fails when executed.
/// Use [`try_build_migration_plan`] to report an opaque-index conflict in Rust.
pub fn build_migration_plan(
    backend: DatabaseBackend,
    current: &SchemaModel,
    target: &SchemaModel,
) -> MigrationPlan {
    try_build_migration_plan(backend, current, target).unwrap_or_else(|_| MigrationPlan {
        backend,
        steps: Vec::new(),
        statements: vec![
            match backend {
                DatabaseBackend::Postgres => {
                    "DO $$ BEGIN RAISE EXCEPTION 'conflicting opaque catalog index'; END; $$"
                }
                DatabaseBackend::Mssql => "THROW 50000, 'Conflicting opaque catalog index', 1",
                DatabaseBackend::Sqlite | DatabaseBackend::Mysql => {
                    "SELECT /* conflicting opaque catalog index */ FROM"
                }
            }
            .to_owned(),
        ],
    })
}

/// Build a migration plan and report a conflicting opaque catalog index.
/// The plan preserves opaque indexes on retained tables.
pub fn try_build_migration_plan(
    backend: DatabaseBackend,
    current: &SchemaModel,
    target: &SchemaModel,
) -> crate::Result<MigrationPlan> {
    try_build_migration_plan_with_settings(
        backend,
        current,
        target,
        crate::graphql::orm::core::PlanSettings::default_settings(),
    )
}

pub(in crate::graphql::orm) fn try_build_migration_plan_with_settings(
    backend: DatabaseBackend,
    current: &SchemaModel,
    target: &SchemaModel,
    settings: crate::graphql::orm::core::PlanSettings<'_>,
) -> crate::Result<MigrationPlan> {
    let plan = build_migration_plan_views_with_settings(
        backend,
        &SchemaRef::from(current),
        &SchemaRef::from(target),
        DefaultEquivalence::Pinned8e1,
        settings,
    )?;
    Ok(MigrationPlan {
        backend: plan.backend,
        steps: plan
            .steps
            .into_iter()
            .map(|step| step.into_legacy(current, target))
            .collect(),
        statements: plan.statements,
    })
}

/// Plan with an explicit default comparison profile. Statement rendering is
/// shared and unchanged; the profile only decides whether a column differs.
pub(in crate::graphql::orm) fn build_migration_plan_views_with(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
) -> crate::Result<OwnedMigrationPlan> {
    build_migration_plan_views_with_settings(
        backend,
        current,
        target,
        equivalence,
        crate::graphql::orm::core::PlanSettings::default_settings(),
    )
}

pub(in crate::graphql::orm) fn build_migration_plan_views_with_settings(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target: &SchemaRef<'_>,
    equivalence: DefaultEquivalence,
    settings: crate::graphql::orm::core::PlanSettings<'_>,
) -> crate::Result<OwnedMigrationPlan> {
    let empty_extensions = Vec::new();
    let mut target_for_backend = target.clone();
    if backend != DatabaseBackend::Postgres {
        target_for_backend.extensions = &empty_extensions;
    }
    let steps = diff_schema_views_with_settings(
        backend,
        current,
        &target_for_backend,
        equivalence,
        settings,
    )?;
    let statements = render_owned_plan_steps(
        backend,
        current,
        &target_for_backend,
        &steps,
        NewTableRendering::CreateOnly(settings.sqlite_retention_context),
    );
    Ok(OwnedMigrationPlan {
        backend,
        steps,
        statements,
    })
}

/// How a plan renders the append-only objects of tables it creates.
#[derive(Clone, Copy, Debug)]
pub(in crate::graphql::orm) enum NewTableRendering {
    /// `CREATE` statements only, given the state of the live context table.
    CreateOnly(SqliteRetentionContext),
    /// The rendering that the owned planning replay recipes freeze.
    #[cfg(feature = "owned-planning-replay")]
    PinnedRecipe,
}

/// Decides which new table, if any, creates the shared SQLite retention
/// context. The table serves every purge-enabled table, so a plan must neither
/// create it twice nor assume a table that is not there.
struct SqliteRetentionContextPlan {
    rendering: NewTableRendering,
    present: bool,
}

impl SqliteRetentionContextPlan {
    fn new<'a, 'schema: 'a>(
        rendering: NewTableRendering,
        current: impl IntoIterator<Item = &'a crate::graphql::orm::owned_schema::TableRef<'schema>>,
        steps: &[OwnedMigrationStep],
    ) -> Self {
        let present = match rendering {
            // Introspection reports purge only with a valid context table.
            NewTableRendering::CreateOnly(SqliteRetentionContext::Absent) => {
                current.into_iter().any(|table| table.retention_purge)
            }
            NewTableRendering::CreateOnly(SqliteRetentionContext::Usable) => true,
            // Maintenance of an existing table in this plan replaces the
            // damaged table. Otherwise the CREATE has to fail on it.
            NewTableRendering::CreateOnly(SqliteRetentionContext::Damaged) => {
                steps.iter().any(|step| {
                    matches!(
                        step,
                        OwnedMigrationStep::SetAppendOnly {
                            enabled: true,
                            retention_purge: true,
                            ..
                        }
                    )
                })
            }
            // The recipe recreates the table for every new purge table.
            #[cfg(feature = "owned-planning-replay")]
            NewTableRendering::PinnedRecipe => false,
        };
        Self { rendering, present }
    }

    fn create_table(&mut self, retention_purge: bool) -> NewTableAppendOnly {
        match self.rendering {
            NewTableRendering::CreateOnly(_) => {
                let create_retention_context = retention_purge && !self.present;
                self.present |= retention_purge;
                NewTableAppendOnly::CreateOnly {
                    create_retention_context,
                }
            }
            #[cfg(feature = "owned-planning-replay")]
            NewTableRendering::PinnedRecipe => NewTableAppendOnly::PinnedRecipe,
        }
    }
}

pub(in crate::graphql::orm) fn render_owned_plan_steps(
    backend: DatabaseBackend,
    current: &SchemaRef<'_>,
    target_for_backend: &SchemaRef<'_>,
    steps: &[OwnedMigrationStep],
    new_tables: NewTableRendering,
) -> Vec<String> {
    if let Some(error) = steps
        .iter()
        .find_map(|step| validate_step_rendering(backend, &StepRef::from(step)).err())
    {
        return vec![refused_step_sql(backend, error).to_owned()];
    }
    match backend {
        DatabaseBackend::Sqlite => {
            let current_tables = current
                .tables
                .iter()
                .map(|table| (table.table_name.as_str(), table))
                .collect::<std::collections::BTreeMap<_, _>>();
            let target_tables = target_for_backend
                .tables
                .iter()
                .map(|table| (table.table_name.as_str(), table))
                .collect::<std::collections::BTreeMap<_, _>>();
            let rebuild_tables = steps
                .iter()
                .filter(|step| sqlite_requires_table_rebuild(&StepRef::from(*step)))
                .filter_map(|step| migration_step_table_name(&StepRef::from(step)))
                .collect::<std::collections::BTreeSet<_>>();
            let mut statements = Vec::new();
            let mut rebuilt_tables = std::collections::BTreeSet::new();
            let mut retention_context = SqliteRetentionContextPlan::new(
                new_tables,
                current_tables.values().copied(),
                steps,
            );

            if !rebuild_tables.is_empty() {
                statements.push("PRAGMA foreign_keys = OFF".to_string());
            }

            for step in steps {
                let table_name = migration_step_table_name(&StepRef::from(step));
                if let Some(table_name) = table_name
                    && rebuild_tables.contains(table_name)
                {
                    if rebuilt_tables.insert(table_name.to_string())
                        && let (Some(current_table), Some(target_table)) = (
                            current_tables.get(table_name),
                            target_tables.get(table_name),
                        )
                    {
                        if let Some((before, after)) = steps.iter().find_map(|step| match step {
                            OwnedMigrationStep::SetCompositeUniques {
                                table_name: name,
                                before,
                                after,
                            } if name == table_name => Some((before, after)),
                            _ => None,
                        }) {
                            let is_additive_sqlite_add_column =
                                |step: &OwnedMigrationStep| match step {
                                    OwnedMigrationStep::AddColumn { column, .. } => {
                                        !sqlite_requires_table_rebuild(&StepRef::from(step))
                                            && !column.is_primary_key
                                            && !column.is_unique
                                    }
                                    _ => false,
                                };
                            let mixed = steps.iter().any(|step| {
                                migration_step_table_name(&StepRef::from(step)) == Some(table_name)
                                    && !matches!(
                                        step,
                                        OwnedMigrationStep::SetCompositeUniques { .. }
                                            | OwnedMigrationStep::CreateIndex { .. }
                                            | OwnedMigrationStep::DropIndex { .. }
                                    )
                                    && !is_additive_sqlite_add_column(step)
                            });
                            if !mixed {
                                for add_step in steps.iter().filter(|step| {
                                    migration_step_table_name(&StepRef::from(*step))
                                        == Some(table_name)
                                        && is_additive_sqlite_add_column(step)
                                }) {
                                    statements.extend(render_migration_step_view(
                                        backend,
                                        &StepRef::from(add_step),
                                    ));
                                }
                            }
                            statements.push(sqlite_unique_rebuild_directive(
                                table_name, before, after, mixed,
                            ));
                        } else {
                            statements.extend(render_sqlite_table_rebuild_statements(
                                current_table,
                                target_table,
                            ));
                        }
                    }
                    if matches!(
                        step,
                        OwnedMigrationStep::CreateIndex { .. }
                            | OwnedMigrationStep::DropIndex { .. }
                    ) {
                        statements
                            .extend(render_migration_step_view(backend, &StepRef::from(step)));
                    }
                    continue;
                }
                match step {
                    OwnedMigrationStep::CreateTable(table) => {
                        let creation = retention_context.create_table(table.retention_purge);
                        statements.extend(render_create_table_step(
                            backend,
                            &table.borrowed(),
                            creation,
                        ));
                    }
                    _ => {
                        statements.extend(render_migration_step_view(backend, &StepRef::from(step)))
                    }
                }
            }

            if !rebuild_tables.is_empty() {
                statements.push("PRAGMA foreign_keys = ON".to_string());
            }

            statements
        }
        _ => steps
            .iter()
            .flat_map(|step| render_migration_step_view(backend, &StepRef::from(step)))
            .collect::<Vec<_>>(),
    }
}

/// File name for a rendered migration: `<version>_<description>.sql`.
/// The description is lowercased and every character that is not an ASCII letter
/// or digit becomes `_` (one `_` per character, so spaces and non-ASCII letters each
/// become one), then leading and trailing `_` are trimmed. `version` is used
/// verbatim and is not sanitized, so pass only a trusted version.
pub fn migration_filename(version: &str, description: &str) -> String {
    let normalized = description
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    format!("{}_{}.sql", version, normalized)
}

/// Render a plan as SQL file text: `-- version:`, `-- description:` and
/// `-- backend:` comment lines, then every statement on its own line, with a `;`
/// appended to any that does not already end in one. `version` and `description`
/// are written into the comment lines as given, so a newline in either ends the
/// comment; pass trusted values.
pub fn render_migration_file(plan: &MigrationPlan, version: &str, description: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("-- version: {}\n", version));
    out.push_str(&format!("-- description: {}\n", description));
    out.push_str(&format!("-- backend: {:?}\n\n", plan.backend));
    for statement in &plan.statements {
        out.push_str(statement);
        if !statement.trim_end().ends_with(';') {
            out.push(';');
        }
        out.push('\n');
    }
    out
}

/// Render a migration and write it to the named directory, creating parent
/// directories as needed. If the file already exists, this overwrites it.
///
/// This function performs blocking filesystem I/O. From async code, call it
/// on a blocking thread, for example with `tokio::task::spawn_blocking`.
///
/// # Errors
///
/// Returns the I/O error if creating the directory or writing the file fails.
pub fn write_migration_file(
    directory: impl AsRef<std::path::Path>,
    plan: &MigrationPlan,
    version: &str,
    description: &str,
) -> Result<std::path::PathBuf, std::io::Error> {
    let path = directory
        .as_ref()
        .join(migration_filename(version, description));
    std::fs::create_dir_all(directory.as_ref())?;
    std::fs::write(&path, render_migration_file(plan, version, description))?;
    Ok(path)
}
