//! Synthetic-full chain compaction.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use uuid::Uuid;

use crate::{
    BACKUP_FORMAT_VERSION, BackupChangeAction, BackupError, BackupExecutionOptions, BackupKind,
    BackupRepository, BackupRow, BackupSnapshotManifest, DATABASE_EXPORT_FORMAT,
    DatabaseBackupManifest, ObjectBackupEntry, RepositoryLock, TableBackupEntry,
    backup::{
        SnapshotWrite, claim_snapshot_id, remove_failed_snapshot,
        write_manifest_tracked_with_identity,
    },
    database_table_key,
    manifest::required_authenticator,
    payload::encode_jsonl_entries,
};

/// Request metadata for synthetic-full compaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactChainRequest {
    /// Synthetic-full snapshot id to write.
    pub snapshot_id: Uuid,
    /// Source snapshot id whose chain should be compacted.
    pub source_snapshot_id: Uuid,
    /// Snapshot creation time as UTC Unix seconds.
    pub created_at: i64,
    /// Stable application identifier.
    pub app_id: String,
    /// Application version that produced the synthetic full.
    pub app_version: String,
}

/// Result returned after synthetic-full compaction.
#[derive(Clone, Debug, PartialEq)]
pub struct CompactChainResult {
    /// Manifest written for the synthetic-full snapshot.
    pub manifest: BackupSnapshotManifest,
}

/// Compacts a full-plus-incremental chain into a synthetic full snapshot.
///
/// Like [`crate::create_full_backup`], it refuses a snapshot id already in use,
/// checks the merged synthetic full against the repository's capacity limits
/// before writing any payload, and removes its payloads if it fails or is
/// cancelled before the manifest write.
///
/// `Create` and `Update` incremental changes whose `row` is `None` are refused
/// fail-closed with [`BackupError::MissingCompactionChangeRow`] before writing
/// any synthetic table blobs or manifest.
/// Every format-2 input requires its own host-held checksum in
/// [`crate::LegacyManifestPolicy::TrustPinned`]. A valid unbound seal alone
/// cannot establish the repository provenance of the synthetic full.
/// Authenticated format-3 object reads enforce recorded `size_bytes` ceilings by
/// default (retaining per-manifest provenance across mixed chains and keeping
/// the smallest recorded size per content key across enforcing manifests)
/// unless the sealing key opted out through
/// [`crate::ManifestAuthenticator::without_object_size_limits_for_key`].
///
/// # Errors
///
/// Returns [`BackupError`] if the source chain cannot be loaded or verified,
/// payloads cannot be parsed, or synthetic table/manifest blobs cannot be
/// written.
pub async fn compact_chain(
    repository: &dyn BackupRepository,
    request: CompactChainRequest,
) -> Result<CompactChainResult, BackupError> {
    compact_chain_with_options(repository, request, &BackupExecutionOptions::default()).await
}

/// Compacts a chain with explicit execution options.
///
/// # Errors
///
/// Returns [`BackupError`] if the source chain cannot be loaded or verified,
/// locking fails, payloads cannot be parsed, or synthetic table/manifest blobs
/// cannot be written.
pub async fn compact_chain_with_options(
    repository: &dyn BackupRepository,
    request: CompactChainRequest,
    options: &BackupExecutionOptions,
) -> Result<CompactChainResult, BackupError> {
    required_authenticator(repository)?.require_repository_identity()?;
    let lock = RepositoryLock::acquire_for(repository, &options.lock, "compaction").await?;
    let snapshot_id = request.snapshot_id;
    let mut write = SnapshotWrite::default();
    let result = compact_chain_inner(repository, request, options, &mut write).await;
    let result = remove_failed_snapshot(repository, snapshot_id, &write, result).await;
    lock.finish(result, |result| Some(result.manifest.snapshot_id))
        .await
}

async fn compact_chain_inner(
    repository: &dyn BackupRepository,
    request: CompactChainRequest,
    options: &BackupExecutionOptions,
    write: &mut SnapshotWrite,
) -> Result<CompactChainResult, BackupError> {
    // Under the lock, refuse a foreign durable identity before reading or writing.
    let verified_identity = crate::manifest::repository_identity(repository, true).await?;
    claim_snapshot_id(repository, request.snapshot_id, write).await?;
    options.cancellation.check()?;
    let limits = repository.capacity_limits();
    let mut cached_identity = Some(verified_identity);
    let chain = crate::manifest::load_manifest_chain_with_identity(
        repository,
        request.source_snapshot_id,
        &mut cached_identity,
    )
    .await?;
    if !cfg!(feature = "canonical-journal-keys")
        && chain.iter().any(|manifest| {
            manifest
                .graphql_orm_schema_hash
                .starts_with(crate::database::CANONICAL_KEY_SCHEMA_PREFIX)
        })
    {
        return Err(BackupError::UnsupportedOperation {
            operation: "compacting a canonical PostgreSQL chain requires the canonical-journal-keys feature for exact float decoding".into(),
        });
    }
    let authenticator = required_authenticator(repository)?;
    let legacy_pins = match authenticator.legacy_manifest_policy() {
        crate::LegacyManifestPolicy::TrustPinned(pins) => Some(pins),
        _ => None,
    };
    for manifest in &chain {
        if manifest.format_version == 2
            && legacy_pins.and_then(|pins| pins.get(&manifest.snapshot_id))
                != Some(&manifest.checksum)
        {
            // A format-2 seal authenticates content, not its repository. Only
            // independent host records may authorize binding it to this one.
            return Err(BackupError::LegacyManifestRefused {
                snapshot_id: manifest.snapshot_id,
            });
        }
    }

    // Verify all unique objects across the chain once with bounded concurrency,
    // cooperative cancellation, and authenticated per-manifest size bounds.
    let verified_object_sizes = crate::verify::verify_chain_objects_unlocked(
        repository,
        &chain,
        authenticator,
        options.object_concurrency,
        &options.cancellation,
    )
    .await?;

    let mut table_rows = BTreeMap::<String, BTreeMap<String, BackupRow>>::new();
    let full_manifest = chain
        .first()
        .ok_or_else(|| BackupError::InvalidManifestChain {
            reason: "manifest chain is empty".to_string(),
        })?;
    options.cancellation.check()?;
    for table in crate::restore::load_table_exports(repository, full_manifest).await? {
        let rows = table_rows.entry(table.table_name).or_default();
        for row in table.rows {
            rows.insert(row.primary_key.clone(), row);
        }
    }

    // A composite-key table's rows are identified by a canonical JSON array of key parts. The
    // change journal cannot name such rows, so a chain that changes one would resurrect or
    // duplicate rows. Refuse it instead. Manifests carry no key descriptors, so a table counts as
    // composite when every base row's identity is such an array; a single-key table whose every
    // key happens to look like one is refused too, which fails closed. The journal already refuses
    // composite-key events, so this guards chains written by other producers.
    let composite = table_rows
        .iter()
        .filter(|(_, rows)| {
            !rows.is_empty()
                && rows.keys().all(|key| {
                    serde_json::from_str::<Vec<String>>(key).is_ok_and(|parts| parts.len() >= 2)
                })
        })
        .map(|(table, _)| table.clone())
        .collect::<BTreeSet<_>>();
    for manifest in chain.iter().skip(1) {
        options.cancellation.check()?;
        for change in crate::restore::load_change_exports(repository, manifest).await? {
            if composite.contains(&change.table_name) {
                return Err(BackupError::InvalidManifestChain {
                    reason: format!(
                        "incremental changes to composite-key table {} cannot be compacted",
                        change.table_name
                    ),
                });
            }
            match change.action {
                BackupChangeAction::Create | BackupChangeAction::Update => {
                    let Some(row) = change.row else {
                        return Err(BackupError::MissingCompactionChangeRow {
                            snapshot_id: manifest.snapshot_id,
                            table_name: change.table_name,
                            primary_key: change.primary_key,
                            action: change.action,
                        });
                    };
                    table_rows
                        .entry(change.table_name)
                        .or_default()
                        .insert(change.primary_key, row);
                }
                BackupChangeAction::Delete => {
                    table_rows
                        .entry(change.table_name)
                        .or_default()
                        .remove(&change.primary_key);
                }
            }
        }
    }

    let stage_name = format!("snapshots/{}/database", request.snapshot_id);
    let mut encoded_tables = Vec::with_capacity(table_rows.len());
    let mut row_count = 0_u64;
    let mut stage_decoded = 0_u64;
    for (table_name, rows_map) in table_rows {
        options.cancellation.check()?;
        let rows: Vec<BackupRow> = rows_map.into_values().collect();
        let table_row_count = rows.len() as u64;
        let content_key = database_table_key(request.snapshot_id, &table_name);
        let encoded = encode_jsonl_entries(
            rows,
            content_key.clone(),
            stage_name.clone(),
            limits,
            stage_decoded,
        )
        .await?;
        stage_decoded = stage_decoded.saturating_add(encoded.decoded_bytes);
        row_count += table_row_count;
        encoded_tables.push((
            TableBackupEntry {
                table_name,
                row_count: table_row_count,
                content_key,
                sha256_hex: encoded.sha256_hex,
            },
            encoded.bytes,
        ));
    }

    let mut table_entries = Vec::with_capacity(encoded_tables.len());
    for (entry, bytes) in encoded_tables {
        options.cancellation.check()?;
        repository.put_blob(&entry.content_key, bytes).await?;
        table_entries.push(entry);
    }

    let mut object_entries = compact_object_entries(&chain);
    for object in &mut object_entries {
        if let Some(&verified_size) = verified_object_sizes.get(&object.content_key) {
            object.size_bytes = verified_size;
        }
    }
    options.cancellation.check()?;
    let latest = chain
        .last()
        .ok_or_else(|| BackupError::InvalidManifestChain {
            reason: "manifest chain is empty".to_string(),
        })?;
    let mut manifest = BackupSnapshotManifest {
        format_version: BACKUP_FORMAT_VERSION,
        snapshot_id: request.snapshot_id,
        parent_snapshot_id: None,
        created_at: request.created_at,
        app_id: request.app_id,
        app_version: request.app_version,
        graphql_orm_schema_version: latest.graphql_orm_schema_version.clone(),
        graphql_orm_schema_hash: latest.graphql_orm_schema_hash.clone(),
        database_backend: latest.database_backend.clone(),
        backup_kind: BackupKind::SyntheticFull,
        database: DatabaseBackupManifest {
            export_format: DATABASE_EXPORT_FORMAT.to_string(),
            compression: crate::BackupCompression::Zstd,
            row_count,
            table_count: table_entries.len() as u64,
            tables: table_entries,
            changes: Vec::new(),
        },
        objects: object_entries,
        tombstones: Vec::new(),
        metadata: latest.metadata.clone(),
        checksum: String::new(),
        authentication: None,
    };

    write_manifest_tracked_with_identity(repository, &mut manifest, write, Some(verified_identity))
        .await?;

    Ok(CompactChainResult { manifest })
}

fn compact_object_entries(chain: &[BackupSnapshotManifest]) -> Vec<ObjectBackupEntry> {
    let tombstoned_objects = chain
        .iter()
        .flat_map(|manifest| &manifest.tombstones)
        .filter_map(|tombstone| tombstone.object_id)
        .collect::<HashSet<_>>();
    let mut objects_by_id = HashMap::<Uuid, ObjectBackupEntry>::new();

    for manifest in chain {
        for object in &manifest.objects {
            if !tombstoned_objects.contains(&object.object_id) {
                objects_by_id.insert(object.object_id, object.clone());
            }
        }
    }

    let mut objects = objects_by_id.into_values().collect::<Vec<_>>();
    objects.sort_by_key(|object| object.object_id);
    objects
}
