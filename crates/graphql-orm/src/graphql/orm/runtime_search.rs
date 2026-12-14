//! Search documents of runtime collections.
//!
//! A runtime collection with [`RuntimeSearch`] keeps one document per row in
//! the same storage as a static search entity (`__graphql_orm_search_<table>` or
//! the SQLite FTS5 table), keyed by the text of its single primary-key value.

use super::SearchWeight;
use super::backend::OrmBackend;
use super::core::SqlValue;
use super::dialect::{DatabaseBackend, SqlDialect};
use super::runtime_record::RuntimeValue;
use super::runtime_schema::{
    CollectionId, RuntimeCollection, RuntimeSearch, RuntimeSearchWeight, RuntimeValueKind,
    ValidatedRuntimeSchema,
};
use super::search::{
    SearchDocument, SearchDocumentChunk, SearchDocumentSource, search_json_path_text,
};

/// The document key text of a primary-key value: the string itself, the
/// hyphenated lowercase UUID, or the decimal integer, matching what
/// `CAST(<key> AS TEXT)` yields on SQLite and PostgreSQL.
pub(crate) fn search_key_text(value: &RuntimeValue) -> Option<String> {
    match value {
        RuntimeValue::String(value) => Some(value.clone()),
        RuntimeValue::Uuid(value) => Some(value.hyphenated().to_string()),
        RuntimeValue::Integer(value) => Some(value.to_string()),
        _ => None,
    }
}

/// The JSON form of a primary-key value stored beside its document.
pub(crate) fn search_key_json(value: &RuntimeValue) -> serde_json::Value {
    match value {
        RuntimeValue::String(value) => serde_json::Value::String(value.clone()),
        RuntimeValue::Uuid(value) => serde_json::Value::String(value.hyphenated().to_string()),
        RuntimeValue::Integer(value) => serde_json::Value::from(*value),
        _ => serde_json::Value::Null,
    }
}

fn source_alias(index: usize) -> String {
    format!("__gom_search_source_{index}")
}

/// One text column per search entry, in declaration order.
pub(crate) fn source_columns_sql(
    backend: DatabaseBackend,
    collection: &RuntimeCollection,
    search: &RuntimeSearch,
) -> String {
    search
        .fields
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let column = collection
                .fields
                .iter()
                .find(|field| field.id == entry.field)
                .map(|field| backend.quote_identifier(&field.physical_column))
                .unwrap_or_else(|| "NULL".to_string());
            format!("CAST({column} AS TEXT) AS {}", source_alias(index))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn weight(weight: RuntimeSearchWeight) -> SearchWeight {
    match weight {
        RuntimeSearchWeight::A => SearchWeight::A,
        RuntimeSearchWeight::B => SearchWeight::B,
        RuntimeSearchWeight::C => SearchWeight::C,
        RuntimeSearchWeight::D => SearchWeight::D,
    }
}

/// Build a row's search document from the columns selected by
/// [`source_columns_sql`]. String entries contribute their text; JSON entries
/// contribute the string leaves at their path.
pub(crate) fn document_from_row<B: OrmBackend>(
    collection: &RuntimeCollection,
    search: &RuntimeSearch,
    row: &B::Row,
    entity_pk: String,
    entity_pk_json: serde_json::Value,
) -> crate::Result<SearchDocument> {
    let _ = collection;
    let mut chunks = Vec::with_capacity(search.fields.len());
    for (index, entry) in search.fields.iter().enumerate() {
        let Some(raw) = B::try_get_optional_string(row, &source_alias(index))? else {
            continue;
        };
        let text = match &entry.json_path {
            None => raw,
            Some(path) => serde_json::from_str::<serde_json::Value>(&raw)
                .map(|value| search_json_path_text(&value, path))
                .unwrap_or_default(),
        };
        if text.trim().is_empty() {
            continue;
        }
        // Fold accents on every backend, so PostgreSQL documents match folded
        // queries; SQLite's tokenizer folds them again natively.
        let text = if search.remove_diacritics {
            super::runtime_query::fold_diacritics(&text)
        } else {
            text
        };
        chunks.push(SearchDocumentChunk {
            source: match entry.json_path {
                None => SearchDocumentSource::Field {
                    field_name: "runtime",
                },
                Some(_) => SearchDocumentSource::JsonPath {
                    field_name: "runtime",
                    path: "runtime",
                },
            },
            weight: weight(entry.weight),
            text,
        });
    }
    Ok(SearchDocument {
        entity_pk,
        entity_pk_json,
        chunks,
    })
}

/// Options for [`SchemaManager::backfill_runtime_search`](super::SchemaManager::backfill_runtime_search).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RuntimeSearchBackfillOptions {
    /// Rows indexed per batch; each batch is its own transaction. At least 1;
    /// 500 by default.
    pub batch_size: usize,
    /// Stop after this many batches and report progress, so a host can run a
    /// large backfill as its own bounded, fenced job. Unbounded by default.
    pub max_batches: Option<usize>,
}

impl Default for RuntimeSearchBackfillOptions {
    fn default() -> Self {
        Self {
            batch_size: 500,
            max_batches: None,
        }
    }
}

impl RuntimeSearchBackfillOptions {
    /// Index `batch_size` rows per batch.
    #[must_use]
    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size.max(1);
        self
    }

    /// Stop after at most `max_batches` batches.
    #[must_use]
    pub fn with_max_batches(mut self, max_batches: usize) -> Self {
        self.max_batches = Some(max_batches);
        self
    }
}

/// Progress of a runtime search backfill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RuntimeSearchBackfillProgress {
    /// Rows indexed by this call.
    pub processed: u64,
    /// Rows still to index after this call; zero once ready.
    pub remaining: u64,
    /// The index is `ready` and the collection's `search` argument is admitted.
    pub ready: bool,
}

/// Readiness recorded in a runtime search index's metadata row.
pub(crate) const READINESS_BUILDING: &str = "building";
pub(crate) const READINESS_READY: &str = "ready";

fn search_failure(message: &str) -> crate::graphql::errors::OrmPublicError {
    crate::graphql::errors::OrmPublicError::from(sqlx::Error::Protocol(message.to_string()))
}

fn transaction_failure(
    error: super::TransactionError,
) -> super::runtime_migration::RuntimeMigrationError {
    let message = match error {
        super::TransactionError::Rejected(error)
        | super::TransactionError::Retryable(error)
        | super::TransactionError::Failed(error) => error.message,
    };
    super::runtime_migration::RuntimeMigrationError::Database(sqlx::Error::Protocol(message))
}

fn not_declared(collection: &CollectionId) -> super::runtime_migration::RuntimeMigrationError {
    super::runtime_migration::RuntimeMigrationError::Diagnostics(
        super::runtime_migration::RuntimeMigrationDiagnostics(vec![
            super::runtime_migration::RuntimeMigrationDiagnostic {
                code: super::runtime_migration::RuntimeMigrationDiagnosticCode::SearchNotDeclared,
                collection: Some(collection.clone()),
                subject: None,
            },
        ]),
    )
}

/// The parts of a stored index configuration that differ from `expected`,
/// named as in [`RuntimeMigrationDiagnosticCode::SearchConfigurationMismatch`](super::RuntimeMigrationDiagnosticCode::SearchConfigurationMismatch).
/// Readiness and the resume point are progress, not configuration.
fn configuration_mismatch(
    stored: &serde_json::Value,
    expected: &serde_json::Value,
) -> Vec<&'static str> {
    const PROGRESS: [&str; 2] = ["readiness", "backfill_after"];
    let part = |key: &str| match key {
        "fields" | "json_paths" | "relations" => "fields",
        "language" => "language",
        "tokenizer" => "tokenizer",
        "min_token_len" => "min_token_len",
        _ => "index",
    };
    let (Some(stored), Some(expected)) = (stored.as_object(), expected.as_object()) else {
        return vec!["index"];
    };
    let mut parts = std::collections::BTreeSet::new();
    for key in stored.keys().chain(expected.keys()) {
        if PROGRESS.contains(&key.as_str()) {
            continue;
        }
        if stored.get(key) != expected.get(key) {
            parts.insert(part(key));
        }
    }
    // Report in a stable, documented order.
    ["fields", "language", "tokenizer", "min_token_len", "index"]
        .into_iter()
        .filter(|name| parts.contains(name))
        .collect()
}

fn configuration_mismatch_error(
    collection: &CollectionId,
    parts: Vec<&'static str>,
) -> super::runtime_migration::RuntimeMigrationError {
    super::runtime_migration::RuntimeMigrationError::Diagnostics(
        super::runtime_migration::RuntimeMigrationDiagnostics(
            parts
                .into_iter()
                .map(|part| super::runtime_migration::RuntimeMigrationDiagnostic {
                    code: super::runtime_migration::RuntimeMigrationDiagnosticCode::SearchConfigurationMismatch,
                    collection: Some(collection.clone()),
                    subject: Some(part.to_string()),
                })
                .collect(),
        ),
    )
}

/// One backfill batch's outcome.
enum BatchStep {
    /// The index has no metadata row: its storage does not exist.
    Missing,
    /// The stored configuration differs from the supplied declaration; nothing
    /// was written.
    Mismatch(Vec<&'static str>),
    /// Rows indexed by the batch, and whether the index is now ready.
    Indexed(u64, bool),
}

/// The bind form of a key read back as text, typed like the key column so the
/// keyset comparison uses the primary-key index.
fn key_bind(kind: RuntimeValueKind, text: &str) -> Option<SqlValue> {
    match kind {
        RuntimeValueKind::Integer => text.parse().ok().map(SqlValue::Int),
        RuntimeValueKind::Uuid => uuid::Uuid::parse_str(text).ok().map(SqlValue::Uuid),
        RuntimeValueKind::String => Some(SqlValue::String(text.to_string())),
        _ => None,
    }
}

fn key_json(kind: RuntimeValueKind, text: &str) -> serde_json::Value {
    match kind {
        RuntimeValueKind::Integer => text
            .parse::<i64>()
            .map(serde_json::Value::from)
            .unwrap_or(serde_json::Value::Null),
        _ => serde_json::Value::String(text.to_string()),
    }
}

/// Read the readiness metadata of one runtime search index inside a transaction.
async fn read_metadata<B: super::WriteBackend>(
    context: &mut super::MutationContext<'_, B>,
    table: &str,
) -> crate::Result<Option<serde_json::Value>> {
    read_metadata_with(context, table, false).await
}

/// Read the metadata, and with `lock` hold its row (`FOR UPDATE` on
/// PostgreSQL) until the transaction ends. A backfill batch locks it, so a
/// migration that recreates the index either commits before the batch reads
/// the configuration, which the fence then compares, or waits for the batch:
/// the batch never writes back a configuration a migration replaced. SQLite
/// serialises writers.
async fn read_metadata_with<B: super::WriteBackend>(
    context: &mut super::MutationContext<'_, B>,
    table: &str,
    lock: bool,
) -> crate::Result<Option<serde_json::Value>> {
    let column = match B::DIALECT {
        DatabaseBackend::Postgres => "config_json::text",
        _ => "config_json",
    };
    let lock = match B::DIALECT {
        DatabaseBackend::Postgres if lock => " FOR UPDATE",
        _ => "",
    };
    let sql = format!(
        "SELECT {column} AS config_json FROM {} WHERE table_name = ?{lock}",
        super::search::search_metadata_table_name()
    );
    let rows = context
        .fetch_rows(&sql, &[SqlValue::String(table.to_string())])
        .await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let text = B::try_get_string(row, "config_json")?;
    Ok(serde_json::from_str(&text).ok())
}

async fn write_metadata<B: super::WriteBackend>(
    context: &mut super::MutationContext<'_, B>,
    table: &str,
    config: &serde_json::Value,
) -> crate::Result<()> {
    let value = match B::DIALECT {
        DatabaseBackend::Postgres => "?::jsonb",
        _ => "?",
    };
    let sql = format!(
        "UPDATE {} SET config_json = {value} WHERE table_name = ?",
        super::search::search_metadata_table_name()
    );
    context
        .execute(
            &sql,
            &[
                SqlValue::String(config.to_string()),
                SqlValue::String(table.to_string()),
            ],
        )
        .await?;
    Ok(())
}

/// Whether a readiness-tracked index is `ready`. A missing row or readiness is
/// not ready.
pub(crate) fn metadata_ready(config: Option<&serde_json::Value>) -> bool {
    config
        .and_then(|config| config.get("readiness"))
        .and_then(serde_json::Value::as_str)
        == Some(READINESS_READY)
}

/// Mark a readiness-tracked index configuration `building` with no resume
/// point. Returns `false`, changing nothing, for a configuration that does not
/// track readiness (a static search index).
pub(crate) fn mark_building(config: &mut serde_json::Value) -> bool {
    let Some(object) = config.as_object_mut() else {
        return false;
    };
    if !object.contains_key("readiness") {
        return false;
    }
    object.insert("readiness".into(), READINESS_BUILDING.into());
    object.remove("backfill_after");
    true
}

/// The storage that holds the search documents of `table`.
fn document_table(backend: DatabaseBackend, table: &str) -> Option<String> {
    match backend {
        DatabaseBackend::Postgres => Some(super::search::search_table_name(table)),
        DatabaseBackend::Sqlite => Some(super::search::sqlite_fts_table_name(table)),
        DatabaseBackend::Mysql | DatabaseBackend::Mssql => None,
    }
}

impl<B> super::SchemaManager<'_, B>
where
    B: super::RuntimeMutationBackend + super::runtime_migration::RuntimeMigrationBackend,
{
    /// Discard a runtime collection's search documents and mark its index
    /// `building`, in one transaction, so its `search` argument is refused
    /// until [`Self::backfill_runtime_search`] rebuilds the index.
    ///
    /// Call it after the collection's rows were written by anything other
    /// than the ORM's own writes, for example a row-level import: the index
    /// would otherwise stay `ready` with documents that no longer match its
    /// rows. A whole-snapshot restore through `restore_backup_rows` (PostgreSQL
    /// and SQLite) does this itself for every restored table. Resetting an index that is already
    /// `building` restarts its backfill from the first row.
    ///
    /// On PostgreSQL the reset holds the index's metadata row, so it waits
    /// for a running backfill batch and the next batch starts from the reset
    /// state.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeMigrationDiagnosticCode::SearchNotDeclared`](super::RuntimeMigrationDiagnosticCode::SearchNotDeclared)
    /// when the collection has no search or its search storage does not
    /// exist, or a database failure.
    pub async fn reset_runtime_search(
        &self,
        schema: &ValidatedRuntimeSchema,
        collection: &CollectionId,
    ) -> Result<(), super::runtime_migration::RuntimeMigrationError> {
        let found = schema
            .schema()
            .collections
            .iter()
            .find(|candidate| &candidate.id == collection)
            .filter(|candidate| candidate.search.is_some())
            .ok_or_else(|| not_declared(collection))?;
        let table = found.physical_table.clone();
        let documents =
            document_table(B::DIALECT, &table).ok_or_else(|| not_declared(collection))?;
        let tx_mode = if B::DIALECT == DatabaseBackend::Sqlite {
            super::TransactionMode::StateMachine
        } else {
            super::TransactionMode::Default
        };
        let reset = self
            .database
            .transaction(tx_mode, move |tx| {
                Box::pin(async move {
                    let Some(mut config) = read_metadata_with(tx, &table, true).await? else {
                        return Ok(false);
                    };
                    if !mark_building(&mut config) {
                        return Ok(false);
                    }
                    tx.execute(&format!("DELETE FROM {documents}"), &[]).await?;
                    write_metadata(tx, &table, &config).await?;
                    Ok(true)
                })
            })
            .await
            .map_err(transaction_failure)?;
        if reset {
            Ok(())
        } else {
            Err(not_declared(collection))
        }
    }

    /// Whether a runtime collection's search index is `ready`, so its `search`
    /// argument is admitted.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeMigrationDiagnosticCode::SearchNotDeclared`](super::RuntimeMigrationDiagnosticCode::SearchNotDeclared)
    /// for a collection without search, or a database failure.
    pub async fn runtime_search_ready(
        &self,
        schema: &ValidatedRuntimeSchema,
        collection: &CollectionId,
    ) -> Result<bool, super::runtime_migration::RuntimeMigrationError> {
        let found = schema
            .schema()
            .collections
            .iter()
            .find(|candidate| &candidate.id == collection)
            .filter(|candidate| candidate.search.is_some())
            .ok_or_else(|| not_declared(collection))?;
        let table = found.physical_table.clone();
        self.database
            .transaction(super::TransactionMode::Default, move |tx| {
                Box::pin(
                    async move { Ok(metadata_ready(read_metadata(tx, &table).await?.as_ref())) },
                )
            })
            .await
            .map_err(transaction_failure)
    }

    /// Index existing rows of a runtime collection's search storage, resuming
    /// by primary key, and mark it `ready` once every row is indexed.
    ///
    /// Each batch of `options.batch_size` rows is one transaction. On
    /// PostgreSQL it locks the batch's rows (`FOR UPDATE`) while it writes their
    /// documents, so a concurrent writer either waits for the batch or wrote its
    /// own document first; SQLite serialises writers anyway. Progress is
    /// recorded in the index metadata after every batch, so a backfill stopped
    /// by a crash, a cancellation or `max_batches` resumes where it stopped.
    ///
    /// Every batch first compares the stored index configuration (fields,
    /// weights, JSON paths, language, tokenizer, `remove_diacritics` and
    /// minimum token length) with `schema`'s declaration for the collection, in
    /// the batch's own transaction. When they differ, for example because
    /// `schema` is stale and the index was since recreated for another
    /// declaration, the call writes nothing: no document, readiness or resume
    /// point.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeMigrationDiagnosticCode::SearchNotDeclared`](super::RuntimeMigrationDiagnosticCode::SearchNotDeclared)
    /// when the collection has no search or its search storage does not exist,
    /// [`RuntimeMigrationDiagnosticCode::SearchConfigurationMismatch`](super::RuntimeMigrationDiagnosticCode::SearchConfigurationMismatch)
    /// when the stored configuration differs from the declaration, or a
    /// database failure.
    pub async fn backfill_runtime_search(
        &self,
        schema: &ValidatedRuntimeSchema,
        collection: &CollectionId,
        options: RuntimeSearchBackfillOptions,
    ) -> Result<RuntimeSearchBackfillProgress, super::runtime_migration::RuntimeMigrationError>
    {
        let found = schema
            .schema()
            .collections
            .iter()
            .find(|candidate| &candidate.id == collection)
            .ok_or_else(|| not_declared(collection))?;
        let search = found
            .search
            .clone()
            .ok_or_else(|| not_declared(collection))?;
        let found = found.clone();
        let [key_id] = found.primary_key.as_slice() else {
            return Err(not_declared(collection));
        };
        let key_field = found
            .fields
            .iter()
            .find(|field| &field.id == key_id)
            .cloned()
            .ok_or_else(|| not_declared(collection))?;
        let expected: serde_json::Value =
            serde_json::from_str(&super::migrations::search_index_config_json(
                &super::runtime_migration::runtime_search_index_model(&found, B::DIALECT)
                    .ok_or_else(|| not_declared(collection))?,
            ))
            .map_err(|_| not_declared(collection))?;
        let batch_size = options.batch_size.max(1);
        let mut processed = 0_u64;
        let mut batches = 0_usize;
        loop {
            if options.max_batches.is_some_and(|max| batches >= max) {
                break;
            }
            batches += 1;
            let found = found.clone();
            let search = search.clone();
            let key_field = key_field.clone();
            let expected = expected.clone();
            let tx_mode = if B::DIALECT == DatabaseBackend::Sqlite {
                super::TransactionMode::StateMachine
            } else {
                super::TransactionMode::Default
            };
            let step = self
                .database
                .transaction(tx_mode, move |tx| {
                    Box::pin(async move {
                        let table = found.physical_table.clone();
                        let Some(mut config) = read_metadata_with(tx, &table, true).await? else {
                            return Ok(BatchStep::Missing);
                        };
                        // Fence: never index with, or mark ready for, another
                        // declaration than the one stored with the index.
                        let mismatch = configuration_mismatch(&config, &expected);
                        if !mismatch.is_empty() {
                            return Ok(BatchStep::Mismatch(mismatch));
                        }
                        if metadata_ready(Some(&config)) {
                            return Ok(BatchStep::Indexed(0, true));
                        }
                        let key_column = B::DIALECT.quote_identifier(&key_field.physical_column);
                        let mut values = Vec::new();
                        let after = config
                            .get("backfill_after")
                            .and_then(serde_json::Value::as_str)
                            .and_then(|text| key_bind(key_field.value_kind, text));
                        let condition = match after {
                            Some(bind) => {
                                values.push(bind);
                                format!("WHERE {key_column} > ?")
                            }
                            None => String::new(),
                        };
                        let lock = match B::DIALECT {
                            DatabaseBackend::Postgres => " FOR UPDATE",
                            _ => "",
                        };
                        let sql = format!(
                            "SELECT CAST({key_column} AS TEXT) AS __gom_search_key, {} FROM {} {condition} ORDER BY {key_column} LIMIT {batch_size}{lock}",
                            source_columns_sql(B::DIALECT, &found, &search),
                            B::DIALECT.quote_identifier(&table),
                        );
                        let rows = tx.fetch_rows(&sql, &values).await?;
                        let mut last = None;
                        for row in &rows {
                            let key = B::try_get_string(row, "__gom_search_key")?;
                            let document = document_from_row::<B>(
                                &found,
                                &search,
                                row,
                                key.clone(),
                                key_json(key_field.value_kind, &key),
                            )?;
                            super::search::upsert_search_document_for_table_on(
                                tx,
                                &table,
                                search.effective_language(),
                                &document,
                            )
                            .await?;
                            last = Some(key);
                        }
                        let finished = rows.len() < batch_size;
                        let object = config
                            .as_object_mut()
                            .ok_or_else(|| search_failure("search metadata is not an object"))?;
                        if finished {
                            object.insert("readiness".into(), READINESS_READY.into());
                            object.remove("backfill_after");
                        } else if let Some(last) = last {
                            object.insert("readiness".into(), READINESS_BUILDING.into());
                            object.insert("backfill_after".into(), last.into());
                        }
                        write_metadata(tx, &table, &config).await?;
                        Ok(BatchStep::Indexed(rows.len() as u64, finished))
                    })
                })
                .await
                .map_err(transaction_failure)?;
            let (count, ready) = match step {
                BatchStep::Missing => return Err(not_declared(collection)),
                BatchStep::Mismatch(parts) => {
                    return Err(configuration_mismatch_error(collection, parts));
                }
                BatchStep::Indexed(count, ready) => (count, ready),
            };
            processed += count;
            if ready {
                return Ok(RuntimeSearchBackfillProgress {
                    processed,
                    remaining: 0,
                    ready: true,
                });
            }
        }
        let remaining = self.remaining_backfill_rows(&found, &key_field).await?;
        Ok(RuntimeSearchBackfillProgress {
            processed,
            remaining,
            ready: false,
        })
    }

    async fn remaining_backfill_rows(
        &self,
        collection: &RuntimeCollection,
        key_field: &super::runtime_schema::RuntimeField,
    ) -> Result<u64, super::runtime_migration::RuntimeMigrationError> {
        let table = collection.physical_table.clone();
        let key_field = key_field.clone();
        self.database
            .transaction(super::TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let config = read_metadata(tx, &table).await?;
                    let key_column = B::DIALECT.quote_identifier(&key_field.physical_column);
                    let mut values = Vec::new();
                    let condition = match config
                        .as_ref()
                        .and_then(|config| config.get("backfill_after"))
                        .and_then(serde_json::Value::as_str)
                        .and_then(|text| key_bind(key_field.value_kind, text))
                    {
                        Some(bind) => {
                            values.push(bind);
                            format!("WHERE {key_column} > ?")
                        }
                        None => String::new(),
                    };
                    let sql = format!(
                        "SELECT COUNT(*) AS remaining FROM {} {condition}",
                        B::DIALECT.quote_identifier(&table)
                    );
                    let rows = tx.fetch_rows(&sql, &values).await?;
                    let remaining = rows
                        .first()
                        .map(|row| B::try_get_i64(row, "remaining"))
                        .transpose()?
                        .unwrap_or(0);
                    Ok(u64::try_from(remaining).unwrap_or(0))
                })
            })
            .await
            .map_err(transaction_failure)
    }
}

/// Search options of [`SchemaManager::apply_runtime_migration`](super::SchemaManager::apply_runtime_migration).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RuntimeSearchApplyOptions {
    /// Leave new or changed search storage `building` for a host-run
    /// [`backfill_runtime_search`](super::SchemaManager::backfill_runtime_search)
    /// job instead of indexing existing rows during apply.
    pub defer_backfill: bool,
    /// Batching of the apply-time backfill.
    pub backfill: RuntimeSearchBackfillOptions,
}

impl RuntimeSearchApplyOptions {
    /// Defer the backfill to a host-run job.
    #[must_use]
    pub fn deferred() -> Self {
        Self {
            defer_backfill: true,
            ..Self::default()
        }
    }

    /// Run the apply-time backfill with these options.
    #[must_use]
    pub fn with_backfill(mut self, backfill: RuntimeSearchBackfillOptions) -> Self {
        self.backfill = backfill;
        self
    }
}

/// Whether a runtime collection's search storage is `ready`, read without a
/// transaction. A missing metadata row or table is not ready.
pub async fn runtime_search_storage_ready<B: OrmBackend>(pool: &B::Pool, table: &str) -> bool {
    let column = match B::DIALECT {
        DatabaseBackend::Postgres => "config_json::text",
        _ => "config_json",
    };
    let sql = format!(
        "SELECT {column} AS config_json FROM {} WHERE table_name = {}",
        super::search::search_metadata_table_name(),
        B::DIALECT.placeholder(1),
    );
    let Ok(rows) = B::fetch_rows(pool, &sql, &[SqlValue::String(table.to_string())]).await else {
        return false;
    };
    let config = rows
        .first()
        .and_then(|row| B::try_get_string(row, "config_json").ok())
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    metadata_ready(config.as_ref())
}
