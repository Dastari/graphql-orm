---
title: "Migration Guide"
kind: reference
status: active
owner: graphql-orm-backup-maintainers
last_reviewed: 2026-12-13
review_by: 2027-02-01
supersedes: []
---

# Migration Guide

## 0.45.3 to 0.45.4: preserve in-memory databases when restore_target_is_empty is cancelled (#1554)

**No action** required for callers, repositories, or existing snapshots.

- On SQLite, `OrmBackupAdapter::restore_target_is_empty` now starts its
  preflight lease in the probe state (`Begun`) and keeps it there while probing
  after a failed rollback, so cancelling during `BEGIN` or during the
  post-rollback probe preserves caller-built single-connection `sqlite::memory:`
  pools (`Database::new(pool)`). PostgreSQL preflight keeps closing on drop
  until `BEGIN` completes.
- Dropping an active restore or preflight future outside a Tokio runtime panics
  inside SQLx (and closes the connection). Use
  `Database::connect_sqlite("sqlite::memory:")` when an in-memory database must
  survive connection retirement.

## 0.45.2 to 0.45.3: inherit workspace dependencies (#1539)

**No action** required for callers, repositories, or existing snapshots. Moves
repeated inline manifest dependencies to `{ workspace = true }` with identical
resolved dependencies, features, and equivalent packaged manifest requirements.

## 0.45.1 to 0.45.2: take SQLite write locks immediately and guard cancellation in clear_restore_target (#1534)

**No action** required for callers, repositories, or existing snapshots.

- On SQLite, `OrmBackupAdapter::clear_restore_target` now opens its delete
  transaction with `BEGIN IMMEDIATE`, finishes rollback before re-enabling
  foreign keys or returning an error (preserving the original error if rollback
  fails), and discards the connection on drop if cancelled while foreign keys
  are suspended or if SQLx's transaction depth cannot be cleared (for example
  after a `RAISE(ROLLBACK, ...)` trigger).
- **Caller-built single-connection `sqlite::memory:` pools (`Database::new(pool)`):**
  ordinary refused clears that roll back cleanly keep the connection open and
  re-enable foreign keys; cancelling while `PRAGMA foreign_keys = OFF` is
  active or hitting a `RAISE(ROLLBACK, ...)` trigger closes that sole
  connection and clears the in-memory database. Use
  `Database::connect_sqlite("sqlite::memory:")` when an in-memory database must
  survive connection retirement.
- `OrmBackupAdapter::restore_target_is_empty` now awaits `ROLLBACK` on its
  read-only transaction before returning (on both SQLite and PostgreSQL, so on
  a stalled PostgreSQL connection the return waits for the rollback to finish
  or time out) and closes the connection if rollback fails or cancellation
  leaves SQLx's transaction depth stuck (such as after a SQLite read I/O error).

## 0.45.0 to 0.45.1: replace fixed waits in restore and Postgres test helpers (#1542)

**No action** required for callers, repositories, or existing snapshots. Only
test code changes.

## 0.44.1 to 0.45.0: opt-in hybrid post-quantum TLS for PostgreSQL (#1467)

**No action** required for callers, repositories, or existing snapshots. To opt in,
replace `orm-postgres` with `orm-postgres-hybrid-tls` and follow the
[workspace migration guide](../../MIGRATION.md#03300-opt-in-hybrid-post-quantum-tls-for-postgresql-1467).

## 0.44.0 to 0.44.1: order a timing-dependent restore test (#1536)

**No action** required for callers, repositories, or existing snapshots. Only a
test changes.

## 0.43.0 to 0.44.0: cancel-safe export table sinks (#1148)

**No action** required for callers, repositories, or existing snapshots.

- Built-in `BackupTableExportSink` implementations (`StreamingTableUploadSink`
  used by `create_full_backup*` and `CollectingPlanSink` used by
  `plan_full_backup`) now pre-latch a cancellation failure sentinel before each
  `write_table` future is polled and clear it only when the write completes with
  `Ok(())` (recording the real error detail on `Err`).
- If a custom `GraphqlOrmBackupAdapter::export_full` cancels or drops a
  `write_table` future before completion (for example, via a timeout or
  `tokio::select!`) and then returns `Ok(())`, subsequent `write_table` calls
  and backup/plan finalization now fail closed instead of sealing an incomplete
  snapshot, and `create_full_backup*` cleans up any partial snapshot payloads.

## 0.42.0 to 0.43.0: per-table streaming full export/restore and fail-closed row-less compaction (#1130)

**Action needed** for code that:
1. implements `GraphqlOrmBackupAdapter` or `BackupObjectIndex` directly;
2. calls `GraphqlOrmBackupAdapter::{export_full, restore_full}` directly; or
3. compacts incremental chains containing `Create` or `Update` entries with `row: None`.

**No action** for existing repositories and manifests: snapshot format version 3,
repository key layout, checksums, and HMAC-SHA256 seals are unchanged.

### Per-table streaming `GraphqlOrmBackupAdapter::{export_full, restore_full}`

- `export_full(&self, sink: &mut dyn BackupTableExportSink)` replaces
  `export_full(&self) -> Result<Vec<BackupTableExport>, BackupError>`.
  `create_full_backup` passes a streaming sink that validates each table, derives
  object references, encodes JSONL+zstd enforcing `BackupCapacityLimits`, and
  uploads the table payload before requesting the next table (poisoning the sink
  on its first failure, failing closed if `export_full` swallows an error and
  returns `Ok(())`, and cleaning up any already-uploaded snapshot payloads before
  sealing the manifest). Because each table compresses and uploads before the
  next is read, `create_full_backup` keeps the export read snapshot open across
  table uploads (holding back the PostgreSQL `xmin`/vacuum horizon and delaying
  SQLite WAL checkpoints until export finishes). `Vec<BackupTableExport>`
  implements `BackupTableExportSink` for direct callers and tests.
- `restore_full(&self, backup_schema, source: &mut dyn BackupTableExportSource, context)`
  replaces `restore_full(&self, backup_schema, export: Vec<BackupTableExport>, context)`.
  Adapters query `source.table_names()` and pull each table on demand via
  `source.take_table(&table_name)` in their required foreign-key restore order
  while importing every table inside one atomic write transaction (`OrmBackupAdapter`
  on SQLite and PostgreSQL). `restore_snapshot` fails closed if `restore_full`
  returns `Ok(())` without consuming all snapshot tables. Stored-size and SHA-256
  checksum verification still run before any write, but decompression,
  `decompressed_bytes`/`stage_bytes` limit checks, JSON decoding, and manifest
  row-count checks now run lazily per table inside `source.take_table`. A failure
  in a later table therefore arrives after earlier tables have already been handed
  to `restore_full`: `OrmBackupAdapter` on SQLite and PostgreSQL rolls back
  atomically, whereas custom host adapters without a single write transaction lose
  pre-apply buffering for those checks and must roll back or clean up the staging
  target externally. If a table payload fails after at least one table has already
  been yielded to `restore_full`, `restore_snapshot` reports
  `RestoreFailurePhase::Apply` (while `DryRun` and first-table failures still
  report `RestoreFailurePhase::Preparation`). `Vec<BackupTableExport>` implements
  `BackupTableExportSource`.

Before:

```rust
#[async_trait]
impl GraphqlOrmBackupAdapter for MyAdapter {
    async fn export_full(&self) -> Result<Vec<BackupTableExport>, BackupError> {
        Ok(self.tables.clone())
    }

    async fn restore_full(
        &self,
        backup_schema: GraphqlOrmBackupSchema,
        export: Vec<BackupTableExport>,
        context: RestoreContext,
    ) -> Result<(), BackupError> {
        self.apply(backup_schema, export, context).await
    }
}
```

After:

```rust
#[async_trait]
impl GraphqlOrmBackupAdapter for MyAdapter {
    async fn export_full(
        &self,
        sink: &mut dyn BackupTableExportSink,
    ) -> Result<(), BackupError> {
        for table in &self.tables {
            sink.write_table(table.clone()).await?;
        }
        Ok(())
    }

    async fn restore_full(
        &self,
        backup_schema: GraphqlOrmBackupSchema,
        source: &mut dyn BackupTableExportSource,
        context: RestoreContext,
    ) -> Result<(), BackupError> {
        self.apply_streaming(backup_schema, source, context).await
    }
}
```

### Per-table object derivation (`BackupObjectIndex::start_full_export_object_collection`)

`BackupObjectIndex::objects_from_full_export(&self, tables: &[BackupTableExport])`
is replaced by `BackupObjectIndex::start_full_export_object_collection(&self) -> Result<Box<dyn FullExportObjectCollector>, BackupError>`.
Implement `FullExportObjectCollector` to inspect tables as they stream out of
the consistent snapshot without buffering every table, or return
`StaticFullExportObjectCollector::empty()` / `StaticFullExportObjectCollector::new(refs)`
for objectless or externally frozen indexes.

Before:

```rust
#[async_trait]
impl BackupObjectIndex for EmptyObjectIndex {
    async fn objects_from_full_export(
        &self,
        _tables: &[BackupTableExport],
    ) -> Result<Vec<BackupObjectRef>, BackupError> {
        Ok(Vec::new())
    }
}
```

After:

```rust
#[async_trait]
impl BackupObjectIndex for EmptyObjectIndex {
    async fn start_full_export_object_collection(
        &self,
    ) -> Result<Box<dyn FullExportObjectCollector>, BackupError> {
        Ok(Box::new(StaticFullExportObjectCollector::empty()))
    }
}
```

### Fail-closed refusal of row-less `Create` / `Update` changes in `compact_chain`

`compact_chain` and `compact_chain_with_options` now refuse any incremental
`BackupChangeAction::Create` or `BackupChangeAction::Update` entry whose `row`
is `None` with `BackupError::MissingCompactionChangeRow { snapshot_id, table_name, primary_key, action }`
before writing any synthetic table blobs or manifest (instead of silently
ignoring the entry). Take a fresh full backup (or ensure incremental `Create` /
`Update` entries carry their full `BackupRow` payload) before compacting.

## 0.41.0 to 0.42.0: opaque manifest metadata, `#[non_exhaustive]` manifests, and pre-restore metadata validation

**Action needed** for code that:
1. constructs `BackupSnapshotManifest` with a struct literal or destructures it
   without `..`; or
2. implements `GraphqlOrmBackupAdapter` directly (including delegating wrappers
   around `OrmBackupAdapter`).

**No action** for existing repositories and manifests: manifests without
metadata omit `"metadata"` from JSON and canonical checksum/MAC bytes, keep
unchanged checksums and HMAC-SHA256 seals, and require no repository migration.

### `BackupSnapshotManifest` is now `#[non_exhaustive]` and adds `metadata`

`BackupSnapshotManifest` is marked `#[non_exhaustive]` and adds
`pub metadata: BTreeMap<String, String>`. Construct manifests with
`BackupSnapshotManifest::builder` (`BackupSnapshotManifestBuilder`) instead of
struct literals, and add `..` when destructuring.

Before:

```rust
let manifest = BackupSnapshotManifest {
    format_version: BACKUP_FORMAT_VERSION,
    snapshot_id,
    parent_snapshot_id: None,
    created_at,
    app_id: "example-app".to_string(),
    app_version: "1.0.0".to_string(),
    graphql_orm_schema_version: "1".to_string(),
    graphql_orm_schema_hash: schema_hash,
    database_backend: "sqlite".to_string(),
    backup_kind: BackupKind::Full,
    database,
    objects: Vec::new(),
    tombstones: Vec::new(),
    checksum: String::new(),
    authentication: None,
};
```

After:

```rust
let manifest = BackupSnapshotManifest::builder(snapshot_id, BackupKind::Full, database)
    .created_at(created_at)
    .app_id("example-app")
    .app_version("1.0.0")
    .graphql_orm_schema_version("1")
    .graphql_orm_schema_hash(schema_hash)
    .database_backend("sqlite")
    .build();
```

### `GraphqlOrmBackupAdapter` requires `backup_metadata` and `validate_restore_metadata`

`GraphqlOrmBackupAdapter` adds two required methods (with no default bodies so
delegating wrappers cannot silently drop inner metadata or preflight
validators).

Before:

```rust
#[async_trait]
impl GraphqlOrmBackupAdapter for MyWrapper {
    async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError> {
        self.inner.schema_snapshot().await
    }
    // ... other adapter methods ...
}
```

After:

```rust
#[async_trait]
impl GraphqlOrmBackupAdapter for MyWrapper {
    fn backup_metadata(&self) -> Result<BTreeMap<String, String>, BackupError> {
        self.inner.backup_metadata()
    }

    fn validate_restore_metadata(
        &self,
        metadata: &BTreeMap<String, String>,
    ) -> Result<(), BackupError> {
        self.inner.validate_restore_metadata(metadata)
    }

    async fn schema_snapshot(&self) -> Result<GraphqlOrmBackupSchema, BackupError> {
        self.inner.schema_snapshot().await
    }
    // ... other adapter methods ...
}
```

Standalone adapters that do not carry metadata or adapter-level validators
should return `Ok(BTreeMap::new())` and `Ok(())` explicitly.

### Metadata contract and pre-import validation

- **Bounded, opaque, namespaced manifest metadata:** `BackupSnapshotManifest`
  adds `metadata: BTreeMap<String, String>` (omitted from JSON and canonical
  checksum/MAC bytes when empty; covered by both the checksum and the
  host-keyed seal when non-empty). Explicit empty `"metadata": {}` objects are
  rejected during deserialization so sealed legacy manifests cannot be mutated
  with an empty object. Older `graphql-orm-backup` releases (before 0.42.0)
  reject unknown manifest fields and therefore cannot read manifests that carry
  non-empty `metadata` (failing closed with `unknown field \`metadata\``). Keys must use canonical lowercase ASCII
  `<namespace>/<name>` form (for example
  `com.example.module/schema-identity`, at most
  `MAX_MANIFEST_METADATA_KEY_BYTES` = 128 bytes), values must be control-free
  UTF-8 text of at most `MAX_MANIFEST_METADATA_VALUE_BYTES` = 4096 bytes, and a
  manifest holds at most `MAX_MANIFEST_METADATA_ENTRIES` = 64 entries and
  `MAX_MANIFEST_METADATA_TOTAL_BYTES` = 16384 combined bytes. Deserialization
  enforces these bounds incrementally and rejects duplicate keys. Incremental
  chains require identical metadata across parent and child snapshots, and
  `compact_chain` preserves metadata on synthesized full snapshots.
- **Recording metadata:** prefer `BackupSnapshotConfig::with_metadata_entry` /
  `with_metadata` passed to `create_full_backup_with_config` or
  `create_incremental_backup_with_config` (which does not depend on adapter
  forwarding), or configure `OrmBackupAdapter::with_backup_metadata_entry` /
  `with_backup_metadata` (or implement
  `GraphqlOrmBackupAdapter::backup_metadata`). Conflicting values for the same
  key fail closed with `BackupError::InvalidManifestMetadata`. Enabling
  metadata on an existing chain makes the next incremental fail with
  `BackupError::InvalidManifestChain` until a new full backup is taken.
- **Pre-import restore validation:** implement `RestoreMetadataValidator`
  (`Send + Sync + std::panic::RefUnwindSafe`, keeping `RestoreSnapshotConfig`
  `UnwindSafe` and `RefUnwindSafe`) and prefer registering it via
  `RestoreSnapshotConfig::with_metadata_validator` (which runs regardless of
  adapter wrapping), or via
  `OrmBackupAdapter::with_restore_metadata_validator` /
  `GraphqlOrmBackupAdapter::validate_restore_metadata`. Validators run in
  `RestoreFailurePhase::Validation` immediately after authenticating the
  manifest chain and before payload verification, target emptiness checks, or
  `restore_full`. Rejections return `BackupError::RestoreMetadataRejected`
  (detectable with `BackupError::is_restore_metadata_rejected()`, preserving any
  typed cause through `std::error::Error::source`) with zero rows imported.
  `restore_objects` does not run metadata validators; run or dry-run
  `restore_snapshot_with_config` before `restore_objects`. See the
  [usage guide](docs/usage.md#manifest-metadata-and-pre-restore-validation).

## 0.39.0 to 0.41.0: default-on manifest object-size bounds and compaction reads

**Action needed** for hosts that seal format-3 manifests directly through
`authenticate_manifest` with advisory or unmeasured `ObjectBackupEntry::size_bytes`
values, or for hosts upgrading from `0.37.0`, `0.38.0` or `0.39.0` that called
`ManifestAuthenticator::with_object_size_limits_for_key`:

1. **Default-on format-3 object-size bounds and trailing-byte rejection.**
   Format-3 manifests written by `graphql-orm-backup` 0.17.0 or later always
   record measured object sizes. `verify_manifest_and_objects*`,
   `restore_objects*` (both preflight and streaming reads), `restore_snapshot*`
   preflight, and `compact_chain*` (deduplicated chain verification keeping the
   smallest recorded size per `content_key` across enforcing manifests) now
   enforce each authenticated format-3 entry's `size_bytes` as a read ceiling by
   default without opt-in. A smaller configured
   `BackupCapacityLimits::object_bytes` still takes precedence. Oversized stream
   size hints are rejected before polling, and any trailing bytes past the
   recorded size (including after a chunk-aligned boundary) are rejected with
   `BackupError::CapacityExceeded { limit_bytes }` before hashing or forwarding
   to a sink, ensuring tampered or corrupted objects fail and compacted
   manifests record true sizes.
2. **Per-key opt-out for host-sealed advisory sizes.** If your host seals
   format-3 manifests directly with `authenticate_manifest` and stores advisory
   or unmeasured `size_bytes`, opt that key out explicitly on the
   `ManifestAuthenticator` (register retired keys with `with_previous_key`
   first and retain the opt-out while those manifests remain readable):

   ```rust
   let authenticator = ManifestAuthenticator::new(current_key)
       .with_repository_identity(repository_id)
       .with_previous_key(host_sealed_key.clone())
       .without_object_size_limits_for_key(&host_sealed_key)?;
   ```

   Opted-out keys fall back to `BackupCapacityLimits::object_bytes` (which can
   be configured explicitly upward or left `BackupByteLimit::Unbounded`).
   `ManifestAuthenticator::with_object_size_limits_for_key` (introduced in
   `0.37.0`/`0.38.0`) is now `#[deprecated]` and acts as a validated no-op
   because the bound is already enforced by default; callers can remove calls to
   it.
3. **Historical format-1/2 and mixed-provenance compaction (No action).**
   Format-1 and format-2 manifests continue to use
   `BackupCapacityLimits::object_bytes` across verification, restore, and
   compaction. Compaction retains per-manifest provenance across mixed chains,
   so legacy or opted-out entries measure their real size into the compacted
   format-3 synthetic full while library-written format-3 entries in the same
   chain stay bounded at their recorded sizes.
4. **Deduplication comparison bound (No action).** Deduplicating an existing
   repository object during `create_full_backup*` or
   `create_incremental_backup*` bounds the repository comparison read by the
   confirmed source size and fails with `BackupError::CapacityExceeded` if the
   stored blob exceeds it.

See the [usage guide](docs/usage.md#object-verification-restore-and-compaction-ceilings)
for configuration details.

## 0.41.0: Storage 0.27 compatibility

**Action needed** for hosts that pass a storage backend to
`BlobStoreBackupRepository` or `BlobStoreRestoreObjectSink`. Upgrade the
host's direct `graphql-orm-storage` dependency to 0.30 (superseding unreleased
0.27) from the same release or workspace revision as backup so that the host
and adapters share a single `BlobStore` trait identity. Hosts that construct S3
configs also need to wrap their keys in `secrecy::SecretString`. See the
[storage migration](../graphql-orm-storage/MIGRATION.md#0300-zeroizing-s3-secret-access-keys).
Existing backup snapshots require no data migration.

## 0.39.0 to 0.40.0: propagate column backup policy overrides to sort-key shadow columns

**No action** for entities that do not declare `#[graphql_orm(sort_normalizer = ...)]`.
Manifest formats, repository layout, and public signatures are unchanged.

- **Sort-key shadow exclusion under adapter overrides (No action for existing
  entities; run `rebuild_sort_keys` after restoring redacted/excluded sort-keyed
  columns).** When `OrmBackupAdapter::with_column_backup_policy(table, column, ...)`
  overrides a sort-keyed source column to `ColumnBackupPolicy::Exclude` or
  `ColumnBackupPolicy::Redact`, the adapter now automatically applies
  `ColumnBackupPolicy::Exclude` to its companion hidden sort-key shadow column
  so normalized bytes (such as reversible IP encodings or truncated fallback
  bytes) are never exported into backups. This participates in the adapter's
  `stable_schema_hash`. After restoring a backup where a sort-keyed source
  column was redacted or excluded, run `Database::rebuild_sort_keys` so shadow
  keys converge with the restored rows. See
  [Canonical cross-backend sort keys](../../docs/reference/graphql-orm/canonical-sort-keys.md#security-privacy-and-backup-behavior).

## 0.38.0 to 0.39.0: reject trailing bytes beyond authenticated object sizes

**No action** for untampered repositories. Manifest formats, repository layout,
public signatures, and the opt-in scope of
`ManifestAuthenticator::with_object_size_limits_for_key` are unchanged.

- **No silent truncation at chunk boundaries (No action).** When a key is
  configured with `ManifestAuthenticator::with_object_size_limits_for_key`,
  `verify_manifest_and_objects`, `restore_snapshot`, `restore_objects` (both
  preflight and sink reads), and `compact_chain` now pass the repository object
  stream through after checking any declared stream size hint instead of ending
  the stream at `size_bytes`. Any trailing bytes appended beyond the recorded
  size—including immediately after a read chunk boundary—are rejected with
  `BackupError::CapacityExceeded` before hashing or forwarding them to a sink,
  and compacted manifests record only verified object sizes. See the
  [usage guide](docs/usage.md#object-verification-and-restore-ceilings).

## 0.37.0 to 0.38.0: streaming payload codecs, deduplicated reads, and dependency cleanup

**Action needed** if you implement a custom non-reentrant `RestoreObjectSink`
(or rely on the buffered default of `RestoreObjectSink::restore_object_stream`
with a single-object memory budget). **No action** for all other hosts:
manifest formats, repository layout, authentication seals, object-size bounds,
pre-write chain validation, and existing public signatures are unchanged.

- **Concurrent `restore_objects` sink calls (Action needed for non-reentrant or
  single-buffer custom sinks).** `restore_objects` now runs preflight
  verification and `RestoreObjectSink::restore_object_stream` calls
  concurrently across up to `DEFAULT_OBJECT_CONCURRENCY` (8) objects at a time
  (stopping new writes after a failure while awaiting in-flight writes before
  releasing the lock). A custom sink that relies on the buffered default may
  hold up to `8 × buffered_byte_limit()` bytes in memory at once (512 MiB at
  defaults). If your sink is not reentrant or needs a single-object memory
  ceiling, override `RestoreObjectSink::max_concurrency` to return `1`, call
  `BlobStoreRestoreObjectSink::with_max_concurrency(1)`, or pass
  `RestoreObjectsConfig::default().with_object_concurrency(1)` to
  `restore_objects_with_config`.
- **Reduced repository and source I/O (No action).** Full/incremental backups
  batch-deduplicate object `content_key`s and check `blob_exists` before
  uploading while continuing to check decoded, stage, and stored limits before
  any database payload write; `restore_snapshot` keeps pre-write validation of
  every chain database payload (streaming SHA-256 + `buffered_bytes`, without
  full decode) and deduplicated verification of unique chain object blobs
  (with `repository-id` checked once per chain), and adds an explicit opt-in
  (`restore_snapshot_with_config` with `RestoreObjectVerification::SkipObjects`)
  for hosts that verify or restore objects separately before publishing the
  staging database; `compact_chain` verifies each unique object and database
  payload once (continuing to ignore row-less `Create`/`Update` changes for
  compatibility); `prune` and `delete_snapshot` reuse loaded manifests and
  snapshot listings and execute blob deletions with bounded concurrency while
  awaiting every in-flight delete before releasing the lock on error; and
  `BlobStoreRestoreObjectSink` issues `put_blob_if_not_exists` directly without
  a preceding `blob_exists` call.
- **Off-worker streaming JSONL + zstd codecs (No action).** Table and change
  encoding now runs in a single streaming pass and restore decoding parses
  JSONL line-by-line from a bounded `zstd` decoder, both offloaded off Tokio
  async worker threads via `tokio::runtime::Handle::spawn_blocking` (or a
  dedicated OS thread when driven outside Tokio).
- **ORM adapter checks (No action).** `OrmBackupAdapter::restore_target_is_empty`
  short-circuits with `SELECT 1 FROM <table> LIMIT 1`, and
  `OrmBackupObjectIndex` aligns recorded SHA-256 validation with canonical
  lowercase hex.
- **Dependency cleanup (No action).** `graphql-orm-backup` now depends on
  `futures-util` instead of the `futures` umbrella crate and no longer enables
  `secrecy` through its `smb` feature (hosts constructing `SmbStorageConfig`
  depend on `secrecy` directly or via `graphql-orm-storage/smb`).

## 0.36.0 to 0.37.0 authenticated object read ceilings and index limits

**No action** for existing manifests. Format-3 manifests written by
graphql-orm-backup 0.17.0 or later record measured sizes. You can opt in with
your current signing key through
`ManifestAuthenticator::with_object_size_limits_for_key`. If you seal
manifests yourself with `authenticate_manifest`, designate a key only if every
format-3 manifest sealed with it records measured sizes. See the
[usage guide](docs/usage.md#object-verification-and-restore-ceilings).

**No action** for deduplication. Backup bounds dedupe comparison reads by the
confirmed source size and rejects repository blobs that exceed it with
`BackupError::CapacityExceeded`.

**Action needed** if you configured a repository object limit and want that
same limit to cover live ORM metadata backfill. The repository and
`OrmBackupObjectIndex` are constructed separately. Apply
`index.with_capacity_limits(repository.capacity_limits())` when constructing
the index, or set its backfill limit independently with
`index.with_object_byte_limit(limit)`.

## 0.35.0 to 0.36.0: bounded verification and restore reads

**Action needed** only if your repository stores table or change-log payloads
larger than `BackupCapacityLimits::buffered_bytes` (64 MiB by default) and you
previously relied on `verify_manifest_and_objects` or `verify_object_checksums`
succeeding without raising `buffered_bytes`:

1. **Bounded table and change-log verification (Action needed if payloads
   exceed `buffered_bytes`).** `verify_object_checksums` and
   `verify_manifest_and_objects` (and therefore restore and compaction
   preflight) now enforce `repository.capacity_limits().buffered_bytes` on
   table and change-log payloads and reject streams whose declared size hint
   exceeds the limit before reading. Raise `BackupCapacityLimits::buffered_bytes`
   on the repository handle if legitimate compressed table or change payloads
   exceed 64 MiB.
2. **Per-chunk backup source hashing, ORM metadata backfill limits, and bounded
   live-store conflict checks (No action).** Deduplicated backup object source
   hashing and `OrmBackupObjectIndex` live metadata backfill (configured via
   `with_object_byte_limit` or `with_capacity_limits`) now stop immediately when
   `BackupCapacityLimits::object_bytes` is crossed, and
   `BlobStoreRestoreObjectSink` rejects existing live-store blobs whose metadata
   size differs or whose stream exceeds the object's verified size without
   draining the remainder.
3. **ORM object-index error messages (No action).** Unexpected column types in
   `OrmBackupObjectIndex` now report only the `BackupValue` variant type name
   rather than formatting raw column values.

## 0.34.0 to 0.35.0 Cargo package contents

**No action.** Backup and restore behavior stays the same.
The Cargo package excludes repository agent tooling. No data migration is needed.

## 0.33.0 to 0.34.0: Public API documentation lint

**No action.** The library's public API documentation lint requires no host changes.

## 0.32.0 to 0.33.0

**No action.** Build-time lints and API documentation require no host changes.

## 0.31.0 to 0.32.0: integration test binaries

**No action.** The integration test binaries are grouped by lane.

## 0.30.0 to 0.31.0: Canonical PostgreSQL journal keys

**No action.** Upgrade ORM and backup together when enabling
the optional PostgreSQL encoding. Follow the
[database cutover procedure](../../MIGRATION.md#02190-to-02200-canonical-postgresql-journal-keys),
then enable the `canonical-journal-keys` feature, configure
`OrmBackupAdapter::with_canonical_change_journal_keys`, and take a fresh full
backup. The feature enables exact JSON float decoding for restore and
compaction. A build without it refuses to compact a canonical chain.
Changing a live primary-key storage type or modifier requires a new full
backup and checkpoint. A canonical adapter refuses a legacy parent or a
database in the other mode. Incremental hosts continue to supply their own
change export and checkpoint handling.

## 0.29.0 to 0.30.0: adapter backend selection

**No action.** No snapshot format or data migration is needed. Use backup
0.30.0 and ORM 0.206.0 from the same reviewed workspace revision. In a
multi-backend build, pass an explicitly typed `Database<SqliteBackend>`
or `Database<PostgresBackend>` to the adapter or object index and enable the
corresponding backup adapter feature. Select one adapter feature per build.

## 0.28.1 to 0.29.0: externally managed backup and restore

**No action.** No snapshot format or data migration is needed. Use backup
0.29.0 and ORM 0.204.0 from the same reviewed workspace revision. The
optional ORM integration returns `BACKUP_RESTORE_EXTERNALLY_MANAGED` if the
host opts in on the database handle.
See [restore semantics](docs/restore-semantics.md#externally-managed-databases).

## 0.28.0 to 0.28.1: read snapshot write refusal

**No action.** Use backup 0.28.1 and ORM 0.191.0 from the same reviewed
workspace revision when enabling the optional ORM adapter. A read snapshot
callback refuses restore writes, including target clears (#831).

## 0.27.2 to 0.28.0: breaking release

Backup 0.27.2 to 0.28.0: result and error types, and target clear on
journaled databases. Upgrade backup and, for the optional ORM adapter,
ORM/macros to 0.187.0 on the same reviewed revision.

- **`PruneResult`, `DeleteSnapshotResult` and `BackupError` are
  `#[non_exhaustive]`. Action needed** for code that builds one of the result
  structs with a struct literal or destructures it without `..`, and for a
  `match` on `BackupError` without a wildcard arm: read fields by name, and
  add a `_` arm.
- **`deleted_snapshot_ids` on both results. No action.** It lists the
  snapshots whose deletion completed. Keep recording ids through the
  `SnapshotDeletionObserver`: a call that fails returns no result.
- **`BackupError::SnapshotNotAdmitted`. Action needed** only for code that
  matched the refusal of a revoked or unlisted snapshot as
  `ManifestAuthenticationFailed`: match the new variant, or call
  `is_snapshot_not_admitted()`, which is unchanged.
- **Target clear. No action.** ORM 0.187.0 makes journaled PostgreSQL tables
  refuse `TRUNCATE`; `OrmBackupAdapter::clear_restore_target` now turns the
  journal setting off in its own transaction, which the guard admits. Hosts
  that clear a restore target with their own `TRUNCATE` must do the same, or
  delete the rows; see the
  [workspace migration guide](../../MIGRATION.md#01860-to-01870-breaking-release).
  Take a full backup after a restore to start a new incremental chain.

## 0.27.1 to 0.27.2: install documentation

**No action.** The README now shows how to select a reviewed Git revision.
No data migration is needed.

## 0.27.0 to 0.27.1

**No action.** Test-owned PostgreSQL containers are memory-capped. The library,
manifests and restore behavior are unchanged.

## 0.27.0

**Action needed:** build with Rust 1.97.1 or newer. No data migration is needed.

## To 0.26.0: host-held snapshot records

Upgrade backup to 0.26.0 and, when using the optional ORM adapter, ORM/macros
to 0.165.0 on the same reviewed revision. Existing manifests, keys and
repository identities need no conversion.

- **Source compatible. No action** to keep compiling: no existing type,
  field, variant or function signature changed.
- **Snapshot records are opt-in. Action needed** to close the replay gap:
  until a record is configured, a pruned snapshot that is put back into the
  repository still verifies. Keep one of these outside the repository and
  pass it to the authenticator on every start:
  1. a revocation list: record every id your `SnapshotDeletionObserver` is
     told about and configure `with_revoked_snapshots(ids)`; or
  2. a known-snapshot list: add the id of every snapshot a backup or
     compaction returns, remove the ids the observer is told about, and
     configure `with_known_snapshots(ids)`. This also refuses a snapshot the
     host never wrote down, at the cost of updating the record on every
     backup.
- **Use `prune_observed` and `delete_snapshot_observed`** in place of `prune`
  and `delete_snapshot` to learn the ids. The observer is called under the
  repository lock before each snapshot's first blob is deleted, and its error
  aborts before that snapshot is touched. Make the id durable inside the
  callback: the host then has every deleted id when the call fails after its
  first deletion, is cancelled, or finishes but cannot release the lock
  (`LockReleaseFailed`). It may also hold the id of a snapshot whose deletion
  then failed; revoking a snapshot that is still stored is safe, and the next
  prune removes it. `DeletedSnapshotLog` is an in-memory observer for hosts
  that persist right after the call instead.
- **Detecting a refused snapshot.** The refusal is
  `BackupError::ManifestAuthenticationFailed`; `error.is_snapshot_not_admitted()`
  tells it apart from a bad seal, also through a restore's
  `RestoreStageFailed`.
- **Removing a replayed snapshot.** `prune` fails with such an error while
  one is listed. Delete it with `delete_snapshot(repository, id, ..)`.
- **ORM adapter restore is one transaction. No action.** A failed
  `restore_full` on PostgreSQL or SQLite now leaves the target empty. Hosts
  that restore the tables of searchable runtime collections must backfill
  their search indexes afterwards; see the
  [workspace migration guide](../../MIGRATION.md#01640-to-01650-atomic-restore-search-reset-and-kept-values-on-ignored-denials).

## To 0.25.0: storage 0.16.0

**Windows local roots — Action needed (Windows hosts):**
`LocalBackupRepository::new` and `LocalBackupRepository::open_existing` no
longer exist on Windows, so a Windows build that calls them fails to compile.
Call `LocalBackupRepository::new_trusted_windows_root` or
`LocalBackupRepository::open_existing_trusted_windows_root` instead, and only
when the host protects the repository root, its ancestors and descendants from
concurrent mutation. Links are not enforced as a security boundary in this
mode. Hosts that build `LocalStorageBackend` themselves call
`LocalStorageBackend::new_trusted_windows_root`. The no-follow guarantees below
apply to Unix; Unix hosts need no change. Windows conditional creation uses
atomic no-replace rename.

Unix conditional-create fallback retries the temporary unlink and rolls back on
persistent failure, returning an error rather than success with two links. A
failed rollback is a single-attempt error that must not be replayed.

Move `graphql-orm-backup` and `graphql-orm-storage` together to one reviewed
revision and refresh the lockfile. Storage 0.16.0 is required.

- **Unix local repositories and links. Action needed** only if a local
  repository root contains symbolic links below
  it, or hard-linked files: storage now refuses every key through a link and
  every read of a file with more than one hard link, so such a repository
  fails verification and restore with `InvalidStorageKey` until they are
  replaced with real directories and independent copies. See the storage
  [migration guide](../graphql-orm-storage/MIGRATION.md#0150-to-0160-local-links-listing-pages-and-canonical-keys).
- **Restore reads and content type. No action.** The documented three reads
  per object and two per payload, and the content type local and SMB stores
  do not keep, are existing behaviour. See
  [repository reads](docs/restore-semantics.md#repository-reads).

## To 0.23.0: PostgreSQL mixed-case table restore

When using the optional PostgreSQL ORM adapter, upgrade ORM/macros to 0.159.0
and backup to 0.23.0 on the same reviewed revision. Bare mixed-case table
names retain PostgreSQL's historical folding during target clear and
restore preflight, as they already do during export/import. Existing tables,
backup manifests and metadata need no rename or conversion. SQLite is unchanged.

## To 0.22.0: storage 0.14.0

Move `graphql-orm-backup` and `graphql-orm-storage` together to one reviewed
revision and refresh the lockfile. Storage 0.14.0 is required. No code changes
are needed; see the storage
[migration guide](../graphql-orm-storage/MIGRATION.md#0130-to-0140-cancel-safe-smb-handle-close).

## To 0.21.0: storage 0.13.0

1. Move `graphql-orm-backup` and `graphql-orm-storage` together to one
   reviewed revision and refresh the lockfile. Storage 0.13.0 is required.
2. Manifests are now refused, as `BackupError::InvalidManifestEntry`, when
   their `table_count` or `row_count` does not match their payload entries
   or they list a table twice, and restore refuses a payload whose entry
   count differs from its entry. Every release has written consistent
   counts, so existing repositories are unaffected; a manifest refused for
   this reason was not written by this crate.
3. A database adapter whose `export_full` returns the same table twice now
   fails `create_full_backup` before anything is written. Merge such
   exports in the adapter.
4. Storage's filesystem errors are retryable only for transient kinds, and
   storage error messages no longer contain keys or paths. Retry and
   reporting logic that used `BackupError` messages or `is_retryable` on
   wrapped storage errors sees those changes; see the storage
   [migration guide](../graphql-orm-storage/MIGRATION.md).

## 0.18.0 to 0.19.0: storage 0.12.0

1. Move `graphql-orm-backup` and `graphql-orm-storage` together to one
   reviewed revision and refresh the lockfile. Storage 0.12.0 is required.
2. On S3, lock acquisition and content-object writes can now fail with
   `BackupError` wrapping a non-retryable
   `StorageError::SingleAttemptFailed` when the conditional create's outcome
   is unknown. Do not retry such a backup blindly: the repository lock may
   be held by this attempt. Inspect the lock with `read_repository_lock` and
   follow [locking and recovery](docs/usage.md#locking-and-recovery) before
   running again.
3. On S3, the first lock acquisition on each backend instance now writes,
   re-creates and deletes one `.graphql-orm-probe-<uuid>` object below the
   key prefix, so the repository credentials need write, read and delete
   permission there. A provider that ignores `If-None-Match`, or a probe that
   cannot complete, makes acquisition fail with a non-retryable
   `ConditionalCreateUnverified` storage error instead of granting an unsafe
   lock. See the storage migration guide for the host opt-out and its
   consequences.

## 0.16.0 to 0.17.0: snapshot consistency and repository identity

1. Implement `BackupObjectIndex::objects_from_full_export` for custom indexes.
   Derive the object set solely from its supplied rows. An objectless or
   externally frozen index may return its fixed set explicitly; querying a
   live metadata table is not valid. `export_full` must export all tables in
   one consistent snapshot or fail. The ORM index requires a valid recorded
   checksum for every exported object; backfill checksums before backup and
   include those columns in backup policy. Implement the analogous
   `objects_from_incremental_export(parent_snapshot_id, changes)` method for
   incremental indexes. It must derive references and recorded digests solely
   from that exact exported change set; its default also fails closed. Export
   any required object metadata rows within the same database snapshot.
2. Handle `BackupError::IncompleteRepositoryListing { reason }` in exhaustive
   matches. Existing listing safety checks now return this variant rather than
   `InvalidManifestChain`; do not match error strings.
3. New writes use format 3; older readers cannot read them. `ManifestMac`
   gains `repository_id`, so update struct literals. New seals require the
   repository UUID; `None` represents an older unbound seal only. Call
   `initialize_repository_identity` on an
   authenticated repository, record the returned UUID outside storage, then
   configure `ManifestAuthenticator::with_repository_identity` with that pin.
   This pin is mandatory for format 3 sealing, verification and restore;
   unpinned handles fail closed before a new backup exports or writes payloads.
   Initialization uses atomic conditional creation and never replaces a record.
   Initial enrollment without a pin must create a new record. An existing
   record is refused until the host supplies its independently retained UUID;
   the helper never adopts an identity from storage. It also refuses a record
   replaced between atomic creation and its readback. Alternatively generate and
   retain a UUID in host configuration first; a new backup run
   stores that configured UUID atomically after acquiring the lock.
   Preserve the record when moving the entire repository. A different repository
   must keep its own record and unique host pin; never reuse an identity across
   independent repositories. Copied format-3 manifests from a different repository identity will be refused.
4. Existing backups are not rewritten. Format 2 cannot be bound to a
   repository after the fact: its seal authenticates content with the key, but
   does not bind it to this repository. `AcceptSealedLegacy` accepts valid
   format-2 seals and refuses format 1. Use it only when the key was never
   shared across repositories. Otherwise use `TrustPinned` with the checksums
   you recorded independently; a copied format-2 manifest sealed with a shared
   key is indistinguishable from this repository's own snapshots.

   `TrustPinned` accepts format 1 and format 2 only when each snapshot's
   checksum matches its host-held record. That independent checksum authenticates
   format-1 content even though it has no seal. Format 2 must also pass its
   original seal verification. A pin supplied by repository contents is not a
   host-held record.

   Choose legacy snapshot ids from host records. Do not compact or prune legacy
   snapshots on the strength of `AcceptSealedLegacy` unless those ids are known
   from host records: copied snapshots can affect retention's `keep_last`.
   As an additional safeguard, compaction refuses every format-2 input unless
   individually authenticated by `TrustPinned`, including every format-2 parent
   in a mixed chain. Switch to that policy with all required checksum pins before
   compacting. This permits explicit migration without silently promoting unbound
   content to repository-bound trust.

   A host without historical checksum records can still restore with its
   exclusive old key. If that key was never shared and the snapshot ids are
   known from host records, verify those sealed snapshots first, retain their
   checksums outside the repository, then configure `TrustPinned` to compact.
   Never enroll pins this way when the key was shared or the ids are unknown;
   the repository cannot establish historical provenance in that case.

   **Warning:** `TrustUnauthenticated` is the only policy that accepts format 1
   without independent host-held authentication. A repository writer can forge
   that content and recompute its plain checksum. Prefer `TrustPinned` when
   historical checksum records exist. Do not enable unauthenticated trust to
   migrate sealed format-2 backups.

   The default `Refuse` policy rejects both older formats. Operation requirements
   for existing legacy repositories are:

   | Operation | `Refuse` | `AcceptSealedLegacy` | `TrustPinned` |
   | --- | --- | --- | --- |
   | Restore, object restore, load or verify format 1 | Refused | Refused | Requires that snapshot's independent checksum pin |
   | Restore, object restore, load or verify format 2 | Refused | Requires the old sealing key; still unbound | Requires the old sealing key and that snapshot's checksum pin |
   | Incremental from a chain containing format 2 | Refused | Works with the old sealing key; select parents from host records | Requires pins for every legacy chain member |
   | Compact a chain containing format 2 | Refused | Refused | Requires pins for every legacy chain member |
   | Prune or delete while any listed manifest is legacy | Refused, even if selecting format 3 | Format 2 only; use only with ids known from host records | Requires pins for every listed legacy manifest |
   | New full backup or an independent all-format-3 chain | Works with a host UUID pin | Works with a host UUID pin | Works with a host UUID pin |

   Legacy reads require no identity record or UUID pin. Every format-3 member of
   a mixed chain or repository still requires the host UUID pin and matching
   durable record, regardless of legacy policy. New incremental and compaction
   writes require a host UUID pin and validate/create its durable record under
   the lock before export or payload writes.

   Compaction creates a repository-bound format-3 snapshot; it does not rewrite
   or remove old manifests, or retroactively prove their repository of origin.
   Keep an appropriate legacy policy while old manifests remain, or remove them
   under that policy before switching back to `Refuse`.
5. PostgreSQL roles subject to RLS now fail export, target emptiness checks,
   and search rebuild. Use an administrative role exempt from RLS: a superuser,
   a role with `BYPASSRLS`, or the table owner when RLS is not forced. A permissive
   policy is still RLS and does not qualify. There is no policy-filtered export
   option. ORM and macros move together to
   placeholder 0.136.0 for this change; refresh consumer lockfiles together.

See the [snapshot guarantees](docs/architecture.md#full-backup-flow) and
[format reference](docs/snapshot-format.md#manifest-authentication).

## 0.15.0 to 0.16.0: storage 0.11.0

Update the backup requirement to 0.16.0 and storage to 0.11.0 together, then
refresh the consumer lockfile. Repository layout, manifest format and the
public API are unchanged.

- Follow the storage [0.11.0 migration](../graphql-orm-storage/MIGRATION.md):
  remove `require_signing = false` from SMB configurations. The SMB share must
  support hard links, which Samba and NTFS shares do.
- An SMB content write whose publishing link has an unknown outcome now fails
  with a non-retryable error; treat it like any other failed backup and
  verify the repository before relying on it.
- When the outcome is unknown while acquiring the repository lock, the lock
  may hold this run's record, and nothing releases it: the operation fails
  without a lock to release. The next operation then fails with
  `BackupError::RepositoryLocked` naming this run. Confirm that the run and
  every other writer have stopped, inspect the lock, and remove it with
  `break_repository_lock` for that run. This could already happen before this
  release, when a `FILE_CREATE` response was lost.

## 0.14.0 to 0.15.0: storage 0.10.0

Update the backup requirement to 0.15.0 and storage to 0.10.0 together, then
refresh the consumer lockfile. Repository layout, manifest format and the
public API are unchanged.

- Follow the storage [0.10.0 migration](../graphql-orm-storage/MIGRATION.md):
  SMB repositories on servers that cannot negotiate SMB 3.1.1 must set
  `min_dialect` explicitly, and storage keys under `.graphql-orm-storage` are
  reserved. Keep a repository prefix outside that namespace.
- A custom `BackupRepository` should treat `list_blobs` prefixes as string
  prefixes, as storage does. Built-in callers filter results to the exact
  directory before deleting anything.

## 0.13.0 to 0.14.0: lock records, locked reads and write-side limits

Storage stays on its current version. Repository layout and manifest format
are unchanged; existing snapshots restore as before.

1. **Construct the new fields.** `RepositoryLockOptions` gains `owner_label`,
   `BackupExecutionOptions` gains `cancellation`, `VerificationOptions` gains
   `lock`, `lock_mode` and `cancellation`, `BackupCapacityLimits` gains
   `object_bytes` and `PruneResult` gains `deleted_orphan_blobs`. Struct
   literals need `..Default::default()` or the new fields. `BackupError::RepositoryLocked` gains an `owner` field, so
   patterns must use `{ lock_key, .. }`.
2. **Handle the new errors.** Match `LockNotReleased`, `SnapshotExists`,
   `InvalidRetentionPolicy`, `BackupCapacityExceeded`, `Cancelled`,
   `LockReleaseFailed`, `RepositoryLockNotHeld` and `BreakLockRefused`.
   Compaction onto a used id now reports `SnapshotExists` instead of
   `InvalidManifestChain`. A `LockReleaseFailed` after a backup means the
   snapshot named in `committed_snapshot_id` is complete but the repository
   is still locked.
3. **Use a fresh id per snapshot.** Backups no longer overwrite an id that has
   a manifest or payloads. Do not retry with the same id after an error whose
   outcome is unknown; use a new id and let `prune` remove the leftovers.
4. **Keep at least one snapshot.** `KeepPolicy { keep_last: 0 }` is refused.
   Delete a repository's last snapshot explicitly with `delete_snapshot`.
5. **Serialize restores and verification with writers.** Restore and
   verification now take the exclusive repository lock and fail with
   `RepositoryLocked` while a backup, prune or another restore holds it.
   Schedule them so they do not overlap, or retry after the holder finishes.
   Custom `BackupRepository` wrappers used for restore or verification must
   now forward `put_blob_if_absent` and `delete_blob_once`, because those
   operations acquire and release the lock.
6. **Read-only repositories need the explicit opt-in.** Read credentials are
   no longer enough by default, because taking the lock writes
   `locks/repository.lock`. For read-only credentials, replicas or mounts,
   call `restore_snapshot_with_options` and `restore_objects_with_options`
   with `RestoreOptions { lock_mode: RepositoryLockMode::AssumeNoConcurrentWriters, .. }`,
   and set `VerificationOptions::lock_mode` the same way. Only do this when no
   prune, `delete_snapshot` or `compact_chain` can run against the repository
   meanwhile: one that does can delete blobs mid-read and leave a partly
   applied restore target.
7. **Cancel instead of dropping.** Wrap host-side timeouts around a
   `BackupCancellation` (`BackupExecutionOptions`, `RestoreOptions` or
   `VerificationOptions`) and call `cancel()`. The operation then stops at a
   safe point and releases the lock, or returns `LockNotReleased` naming the
   run whose lock it could not release. Dropping a backup, restore or
   verification future leaves the lock in place until it is broken.
8. **Do not rewrite manifests.** `write_manifest` now refuses an existing
   snapshot id with `SnapshotExists`. Write a new snapshot instead; tooling
   that deliberately replaces a manifest must delete it first, with every
   other operation stopped.
9. **Keep owner labels short.** `RepositoryLockOptions::owner_label` is
   limited to 1024 bytes without control characters.
10. **Check limits before upgrading large repositories.** Backups now refuse
   payloads that restore with the same handle would refuse. If a backup
   fails with `BackupCapacityExceeded`, raise the reported limit on the
   repository handle used for both backup and restore after reviewing the
   memory budget.
11. **Recover stuck locks explicitly.** A crashed or dropped run leaves
   `locks/repository.lock` with an owner record. Read it with
   `read_repository_lock`, confirm that run and every other writer have
   stopped, then call `break_repository_lock` with its `run_id` and a minimum
   age. Locks written by 0.13.0 or earlier have no owner record and still need
   offline removal after quiescing every writer. Prefer
   `BackupCancellation` over dropping a backup future: it releases the lock.

## 0.12.1 to 0.13.0: authenticated manifests and constrained restore targets

This is a breaking change. Read the
[trust model](docs/architecture.md#trust-model) first. Storage stays on its
current version.

1. **Provision a manifest key.** Generate at least 32 random bytes and keep
   them in the host's secret store, separate from the backup repository and
   from anyone who can write it. Use one key per repository or environment.
   Losing the key makes the repository's manifests unverifiable.
2. **Attach it to every repository handle** that backs up, restores,
   verifies, compacts or prunes:

   ```rust,ignore
   let authenticator = ManifestAuthenticator::new(ManifestKey::from_bytes(&key_material)?);
   let repository = LocalBackupRepository::new(root).with_manifest_authenticator(authenticator);
   // or BlobStoreBackupRepository::new(store).with_manifest_authenticator(authenticator)
   ```

   Custom `BackupRepository` implementations, including wrappers, must
   implement `manifest_authenticator`. The default returns `None`, which fails
   closed with `ManifestAuthenticationRequired`.
3. **Constrain object restore.** `BlobStoreRestoreObjectSink::new(store, scope)`
   now needs a `RestoreKeyScope`. Use `RestoreKeyScope::prefixes([...])` for
   the live-store namespaces your objects use, or
   `RestoreKeyScope::entire_store()` only for a store that holds nothing but
   restored objects. The sink no longer overwrites: restore into an empty
   staging namespace, and treat `RestoreObjectConflict` as a target that
   already holds different data. The live store must support atomic
   conditional create; the bundled local, S3 and SMB backends do.
   Custom sinks may override `RestoreObjectSink::check_restore_target`.
4. **Migrate existing snapshots.** Snapshots written by 0.12.x and earlier are
   format 1 and are refused with `LegacyManifestRefused`. While you still trust
   the repository:
   - Record each snapshot you need with its manifest `checksum` (the
     `checksum` field of `snapshots/{id}/manifest.json`), ideally from a copy
     taken before upgrading, and configure
     `LegacyManifestPolicy::TrustPinned` with that map. Prefer this to
     `TrustUnauthenticated`, which accepts any well-formed legacy manifest,
     including one a repository writer adds later.
   - Take a new full backup, or `compact_chain` each chain you need into a
     sealed synthetic full.
   - Prune or delete the legacy snapshots under the same policy.
   - Remove the legacy policy. `prune` and `delete_snapshot` refuse to run
     while any listed manifest fails authentication.
5. **Update error handling** for the new `BackupError` variants and the
   `BackupSnapshotManifest::authentication` field. Code that builds manifests
   by hand must use `BACKUP_FORMAT_VERSION` (now 2), canonical content keys
   from `database_table_key`, `database_changes_key` and `object_content_key`,
   and lowercase SHA-256 digests, then seal with `write_manifest` or
   `authenticate_manifest`.
6. **Check custom sinks and compaction ids.** A custom `RestoreObjectSink`
   must read each object stream to its end and must discard a write whose
   stream ends in an error. `restore_objects` now reports a digest mismatch
   that way, and a sink that stops reading early fails with
   `ChecksumMismatch`. `compact_chain` refuses a `snapshot_id` that already
   exists; pass a new id.
7. **Check backup inputs.** Backups now refuse table names that are not a
   single safe key segment, non-hex digests, and object storage keys that fail
   `graphql-orm-storage` key validation, before writing anything.

Stored payloads and the repository layout are unchanged. Earlier releases
ignore the new `authentication` field, so they can still read 0.13.0
manifests without verifying them; do not keep older releases pointed at a
repository you rely on.

## 0.12.0 to 0.12.1: fail-closed pruning (GHSA-439h-2cx8-xwgx)

Update backup to 0.12.1 and storage to 0.8.1 from one reviewed workspace
revision, then refresh the consumer lockfile. No API, manifest or data
migration is required. `prune` and `delete_snapshot` may now return
`InvalidManifestChain` with "snapshot listing is incomplete". When the check
before deletion fails, nothing has been deleted. When the check before the
object sweep fails, expired snapshots may have been deleted but no object has.
Find out why the listing was incomplete before retrying, and do not work around
it. A dedicated error variant is planned for the next minor release.

## 0.11.1 to 0.12.0: optional ORM public type identity

Upgrade optional ORM adapters and any direct ORM consumer together to ORM
0.80.0/catalog 0.6.0 from one reviewed workspace revision. Concrete public
`Database`, entity metadata and `ColumnBackupPolicy` types must share one source
universe. Storage stays on its existing version. No backup/restore logic,
schema, snapshot manifest or repository-format change; no data migration is
required. This identity alignment does not authorize a backup or restore run.

## 0.11.0 to 0.11.1: package release identity

Update the backup requirement to 0.11.1 and refresh the consumer lockfile when
adopting the reviewed workspace revision. This patch gives the snapshot-format
documentation added after the immutable 0.11.0 tag its own package identity.
There are no new breaking changes, API/SDL changes, data migrations or runtime
changes in this patch. ORM/macros remain at 0.78.0; their existing migration
requirements still apply when adopting the complete workspace revision.

## 0.10.0 to 0.11.0: composite-key tables

Adopt together with `graphql-orm` 0.71.0 from one reviewed revision. Snapshot
format and stored data are unchanged.

- `compact_chain` now fails with `BackupError::InvalidManifestChain` for a
  chain whose incremental changes touch a composite-key table. The 0.71.0
  change journal refuses composite-key events, so chains produced by the ORM do
  not contain such changes. A host that writes its own change exports for a
  composite-key table must take full snapshots of it instead.
- Schemas with a static composite-key entity get a new schema hash in 0.71.0,
  so their earlier backups compare as a different schema. Restore them with the
  previous release, then take a new full backup.
- Restores refuse orphan references and occupied `EmptyDatabase` targets
  before writing. Treat these as validation failures, not partial restores.

## 0.9.0 to 0.10.0: explicit buffer and decompression limits

This is a breaking pre-1.0 capacity-policy change. Previously accepted large
buffered payloads can now fail with `BackupError::CapacityExceeded`; snapshot
format and stored data are unchanged. Update exhaustive error matches.

Defaults are 64 MiB for each buffered repository body or compatibility stream
fallback, 256 MiB for each decoded database payload, and 512 MiB of decoded
payloads across one full/incremental manifest stage. Limits are inclusive.
Stored payloads are limited before decoding; compressed expansion is checked
incrementally before appending output. Before reading frame input, a finite
output cap also sets zstd's maximum history-window size: round down to the next
power of two, with a 1 KiB minimum and a portable 1 GiB maximum. This may reject
otherwise small output encoded with a larger window; the error is `Compression`.
An unbounded override retains the zstd library's default window policy. Decoder
metadata and other overhead still require a separate resource budget.

Each payload's output limit is further clamped to the remaining stage budget,
and aggregate decoded limits are checked before parsing each next payload. They do not limit the whole chain or row count.

For legitimate larger backups, set reviewed finite `BackupCapacityLimits` via
`LocalBackupRepository::with_capacity_limits` or
`BlobStoreBackupRepository::with_capacity_limits`; custom repositories override
`BackupRepository::capacity_limits`. Indexes and sinks override
`buffered_byte_limit` for their buffered compatibility defaults. The built-in
optional `OrmBackupObjectIndex` also defaults its direct buffered
`load_object` to 64 MiB; configure it with `with_buffered_byte_limit`. Missing or
invalid checksum/size metadata is backfilled by incremental hashing and checked
byte counting, without collecting the object or reserving a provider size hint.
Its native `load_object_stream` bypasses that buffered cap so large object streams
remain supported. Recorded sizes cannot constrain buffered allocation; actual
buffered byte checks apply regardless of recorded size. New and deduplicated
backup entries record the byte count observed alongside SHA-256 verification;
compaction normalizes output sizes from verified stored content as well.
Historical manifest `size_bytes` remains advisory for compatibility: valid
content is not rejected solely for a stale size. Object restore performs a
streaming checksum/count preflight and supplies the observed verified size to
the sink, then streams again with the existing checksum guard. This adds a read
pass without whole-object buffering or a transaction guarantee. Existing
historical manifests are not rewritten. Changes between preflight and sink
streaming remain subject to final checksum verification; use staging namespaces
and the existing partial-object recovery rules.
Direct zstd callers use `decompress_payload_with_limit`. `BackupByteLimit::Unbounded` is an
explicit opt-in accepting the associated allocation risk; it is not recommended
for untrusted input. Do not retry capacity errors without changing the relevant
limit or input. Restore errors retain the Q003 stage/progress boundary.

Native streaming implementations bypass compatibility collection. Local repository
stream methods now delegate directly to the storage stream API. This is not a
bounded-RSS guarantee: a custom buffered provider or index may allocate before
returning; a stream's current chunk already exists; parsed JSON, manifests,
adapter exports, accumulated restored/compacted rows and application state may
use additional memory. Streaming source metadata is only an early rejection
hint; actual collected bytes are checked independently. Audit native provider
and adapter behavior and apply process resource limits for hostile input.

## 0.8.0 to 0.9.0: restore failure progress

This is a breaking pre-1.0 error-contract change. `restore_snapshot` returns
`BackupError::RestoreStageFailed { progress, source }` for failures, including
validation and schema/empty-target failures. Update exhaustive `BackupError`
matches and inspect `source` for the original error category, such as
`RestoreSchemaMismatch` or `RestoreTargetNotEmpty`. Direct adapter calls and
`ensure_empty_restore_target` retain their own error boundaries.

`RestoreFailureProgress` identifies the requested snapshot, the failing manifest
when known, the phase and the manifests whose adapter apply calls reported
success. `Validation` runs before apply calls; `Preparation` does not apply the
failing stage, but earlier completed stages can remain. `Apply` has an unknown
outcome and may be partial even when no earlier stage completed. The primary
display contains only phase/progress; the original cause remains available for
trusted diagnostics through the error source chain.

`target_may_have_changed()` describes changes by this attempt, not data that
already existed in the target. Dry run never records completed apply stages or
calls adapter apply methods. Backend/schema validation still occurs before
checking target emptiness or applying rows.

Progress is not permission to resume from the next manifest or retry in place.
Orchestration does not roll back earlier stages or provide a transaction across
the chain. Restore into a disposable empty staging database; if an apply fails,
or later preparation fails after earlier stages applied, quarantine/discard that
staging target through its owner and restart from a fresh empty target after
resolving the failure. An empty-target retry rejects a partially populated target. Cancellation or
dropping the future cannot return progress or roll back an active adapter call;
treat cancellation during apply as an unknown outcome requiring the same recovery.

Object restore is a separate operation and consistency boundary. Earlier objects
may remain after failure, and custom sinks may partially write a failing object;
checksum failure can be reported after writes. Use an isolated staging object
namespace and publish the database/object set only after every required restore
and verification step succeeds. There is no cross-store rollback guarantee.

The snapshot format and stored data need no migration. Keep workspace packages
on one reviewed revision and regenerate `Cargo.lock`.

## 0.7.2 to 0.8.0: fail-closed writer locks

This is a breaking pre-1.0 release. Upgrade all writers sharing a repository
at once; older clients can still delete active locks through stale takeover.
Do not run mixed old/new clients against the same repository.

`RepositoryLock` now borrows its acquisition repository and cannot be cloned
or compared. Replace `lock.release(&repository).await` with
`lock.release().await`. Public signatures naming the handle require its
lifetime, for example `RepositoryLock<'_>`.

Automatic stale takeover is disabled. `RepositoryLockOptions::stale_after_seconds`
and its default constant remain available for source compatibility but have no
effect: old, malformed, and unreadable existing locks all block acquisition.
A slow writer retains exclusion indefinitely. A crashed, cancelled, or timed-out
operation may leave a lock; there is no automatic Drop release or lease expiry.
For deliberate offline recovery, stop and quiesce **all** repository writers,
including older processes, pending tasks and in-flight provider requests, and
ensure no lock handles remain.
Only then remove `locks/repository.lock` using provider administration, and
restart upgraded writers. An ambiguous remote failure requires establishing that
its request has finished before recovery. Never clear a lock based on elapsed
time alone.
Deleting or replacing lock blobs during live operation invalidates exclusion;
this design does not provide fencing against administrative storage mutation.

Custom `BackupRepository` implementations must override `put_blob_if_absent`
with atomic create-if-absent across all writers. The inherited default now
returns `BackupError::UnsupportedOperation` without checking or writing storage;
its streaming default delegates to that fail-closed method. An existence check
followed by a write does not satisfy this contract. Local, SMB and S3 adapters
retain their native atomic conditional creation.

Storage advances independently to 0.7.0 so custom `BlobStore` providers also
fail closed when inheriting conditional creation. Override that method atomically
when using `BlobStoreBackupRepository`; backup maps its unsupported-operation
error to `BackupError::UnsupportedOperation`. Update exhaustive storage error
matches for the new variant.

Lock release now requires explicit `BackupRepository::delete_blob_once` and,
for storage adapters, `BlobStore::delete_blob_once`. Both default to unsupported
without I/O. Custom providers must implement a single-attempt deletion that never
replays by key after a mutation may have reached the server, including after
cancellation or a lost response. Do not delegate to an ordinary delete method
that may retry. Acquisition can succeed while release is unsupported; implement
and verify both capabilities before enabling a custom repository for writers.
Release consumes the handle on success or failure. Failed/cancelled release has
an unknown outcome: never retry by key or reclaim while any request can remain.
Native local release issues one filesystem removal. Native S3 disables SDK
operation retries for lock release. Native SMB never reopens the path after a
possibly applied disposition/close. Ordinary blob deletion retains its existing
provider behavior.
SMB conditional-create failures and cancellation close only the original handle;
there is no shared-key fallback cleanup after that handle closes. Ambiguous
cleanup/disarm may leave an orphan lock until offline recovery.

The snapshot format, repository layout and restore preflight are unchanged. No snapshot/data migration is required. Regenerate `Cargo.lock`
after updating the reviewed monorepo revision.

### Single-attempt error classification

`StorageError::SingleAttemptFailed` preserves the underlying failure in its
source chain and always reports `is_retryable() == false`. Update exhaustive
storage error matches for this added variant as well as `UnsupportedOperation`.
Native single-attempt deletion and the backup adapter never advertise retrying
by key, even when the underlying ordinary I/O/provider failure was retryable.
Non-retryable here does **not** mean the operation had no effect: a request can
have succeeded remotely while its response was lost. Establish quiescence
before offline recovery; never infer that the lock is safe to reclaim from this
flag. Ordinary deletion retains its prior error taxonomy.

## 0.7.1 to 0.7.2

Version 0.7.2 refreshes maintained workspace guidance and establishes a new
immutable package tag for the changed package source tree. The public API,
snapshot manifest, repository-key layout, restore preflight, persisted data,
and feature defaults are unchanged. No schema or data migration is required.
Git consumers should move every selected monorepo package to the same reviewed
full revision and regenerate `Cargo.lock`.

## 0.7.0 to 0.7.1

Version 0.7.1 publishes the maintained documentation and examples and aligns
the workspace with `graphql-orm` 0.22.0 and `graphql-orm-storage` 0.6.1. The
public API, snapshot manifest, repository-key layout, restore preflight, and
persisted data are unchanged. No data migration is required; Git consumers
should update every selected monorepo package to the same reviewed full
revision and regenerate `Cargo.lock`.

## 0.6.0 to 0.7.0: repository consolidation

The source repository is now
`https://github.com/Dastari/graphql-orm.git`. Git consumers should use that URL
for backup, ORM, storage, and AI packages and pin every selected package to one
reviewed full monorepo revision.

The consolidated workspace advances this crate to 0.7.0 and aligns it with
`graphql-orm-storage` 0.6.0 while retaining `graphql-orm` 0.16.0. This is a
pre-1.0 dependency type-universe boundary because public backup contracts use
storage types. It does not otherwise change the backup API, snapshot format,
repository key layout, restore preflight, or persisted data. Regenerate
`Cargo.lock`, verify that the old backup and storage repository URLs are
absent, and rerun the selected repository and ORM conformance checks.

Lock acquisition also closes a provider visibility race: after an atomic
conditional-create collision, a lock that cannot yet be read is treated as
active rather than returning the provider read error or attempting stale-lock
removal. Callers may retry the complete operation later; no data migration is
required.

## 0.5.x to 0.6.0

Version 0.6.0 moves the optional ORM adapter to `graphql-orm` 0.16.0 at
reviewed commit `dd68a001f47f04178bf3389dd47ee952faa6ecf0`. Applications that
use `graphql-orm` directly must use the same canonical Git URL and full
revision so public ORM types resolve from one source.

The reviewed ORM revision owns an optional `auth-agql` bridge that pins
`agql-auth` 0.12.0 at
`3f3b0c5365adfbe436514a681d977b600991b797`. This backup crate does not enable
that feature or depend directly on `agql-auth`: backup and restore
authorization remains a host responsibility. Hosts that enable
`graphql-orm/auth-agql` should retain the ORM-owned exact auth revision.

```toml
graphql-orm-backup = {
    git = "https://github.com/Dastari/graphql-orm.git",
    rev = "<reviewed-full-40-character-commit-sha>",
    version = "0.6.0",
    default-features = false,
    features = ["local", "orm-sqlite"]
}
```

Use `orm-postgres` instead for PostgreSQL. This dependency/type-universe
alignment does not change the public backup API, manifest format, repository
key layout, storage revision, or the fail-closed restore preflight introduced
in 0.5.0.

## 0.4.x to 0.5.0

Version 0.5.0 moves the optional ORM adapter to `graphql-orm` 0.15.0 at the
reviewed commit
`6beef53633befd90a4d4810887a3e4640dc4ad91`. Applications must use the same
canonical Git URL and full revision. The reviewed `graphql-orm-storage` 0.5.0
commit remains `f1a1f06483d5fd3a0b8fd17f013b3ad4dd9849c5`.

This is a breaking pre-1.0 release for `orm` consumers because public adapter
signatures and the re-exported `ColumnBackupPolicy` now belong to the 0.15.0
type universe.

### Backend features

Hosts may continue enabling `orm` and selecting exactly one backend through
their direct `graphql-orm` dependency. The following convenience features are
also available:

```toml
graphql-orm-backup = {
    git = "https://github.com/Dastari/graphql-orm-backup.git",
    rev = "<reviewed-full-40-character-commit-sha>",
    version = "0.5.0",
    default-features = false,
    features = ["local", "orm-sqlite"]
}
```

Use `orm-postgres` instead of `orm-sqlite` for PostgreSQL. Never enable both in
one binary.

### Adapter restore signature

Custom `GraphqlOrmBackupAdapter` implementations must accept the source
manifest schema in `restore_full`:

```rust,ignore
async fn restore_full(
    &self,
    backup_schema: GraphqlOrmBackupSchema,
    export: Vec<BackupTableExport>,
    context: RestoreContext,
) -> Result<(), BackupError>;
```

`restore_snapshot` validates `backup_schema` against `schema_snapshot()` before
checking target emptiness or importing rows. Custom adapters should repeat any
backend-specific descriptor validation at their import boundary.

Dry run now performs the same backend/schema-hash preflight. It still never
calls adapter import methods.

### Column policy overrides

`OrmBackupAdapter::with_column_backup_policy` is now fail-closed when
descriptors are resolved:

- an unknown table or column is an error;
- `Include` may become `Redact` or `Exclude`;
- `Redact` may become `Exclude`; and
- no policy may be weakened.

Effective overrides are included in the backup schema hash. The same reviewed
override configuration must therefore be present during backup and restore.

In 0.4.x, adapter overrides were applied after hashing. A 0.4.x snapshot made
with overrides will not pass 0.5.0's exact compatibility check. Restore such a
snapshot with the pinned 0.4.x dependency into an owned staging target, verify
it, and create a new 0.5.0 full snapshot. Do not rewrite a signed manifest hash
by hand.

Sensitive opaque object references that must be preserved should be declared
`Include` in reviewed entity metadata. A restore operator cannot use the
adapter override API to silently include a field declared `Redact` or
`Exclude`.

### Administrative restore context

Applying an `OrmBackupAdapter` restore requires both
`disable_policies = true` and `disable_change_journal = true`. ORM restore uses
the administrative row-import path rather than generated GraphQL/repository
mutations. These flags do not grant authorization, change the database role,
or bypass database-native row-level security. The host must authorize the
operation, select an appropriate restore role, quiesce the application, and
keep runtimes closed until its own reconciliation and readiness checks pass.

The manifest format and repository key layout remain version 1 and are
otherwise unchanged.

## 0.3.x to 0.4.0

The snapshot format and repository key layout are unchanged. Existing local,
S3-backed, and custom repositories can read and write the same snapshots.

### Streaming trait methods

`BackupRepository`, `BackupObjectIndex`, and `RestoreObjectSink` add streaming
methods. They have buffered default implementations, so existing trait
implementations remain source-compatible and do not need immediate changes.

Providers that handle large stored objects should override:

- `BackupRepository::put_blob_stream`
- `BackupRepository::put_blob_stream_if_absent`
- `BackupRepository::get_blob_stream`
- `BackupObjectIndex::load_object_stream`
- `RestoreObjectSink::restore_object_stream`

`BlobStoreBackupRepository` and `BlobStoreRestoreObjectSink` already provide
native streaming overrides. Small manifests and compressed database table
payloads retain their buffered convenience APIs.

### Native SMB repositories

Enable native SMB without the local provider:

```toml
graphql-orm-backup = {
    version = "0.4.0",
    default-features = false,
    features = ["smb"]
}
```

Construct `graphql-orm-storage::SmbStorageBackend`, erase it to
`Arc<dyn BlobStore>`, and pass it to `BlobStoreBackupRepository`. Do not pass a
mount path or UNC string as native SMB configuration. Existing mounted-share
deployments can continue through `LocalBackupRepository`, preferably under an
explicit legacy provider name.

Credentials remain host-owned runtime inputs. No manifest or repository data
migration is required.

### Dependency identity and release order

Storage 0.5.0 must be released or pinned before backup 0.4.0. Applications that
also use `graphql-orm-storage` directly must resolve the same canonical source
and reviewed revision as this crate; otherwise Rust treats the duplicated
`BlobStore` traits as different types.

### Host authorization

No `agql-auth` migration is required. Hosts continue to authorize
configuration, validation, backup, restore, delete, and prune operations and to
provide an internal trusted path for scheduled backups.

## graphql-orm-backup 0.18.0

Test infrastructure only: no API or data migration required. Owned PostgreSQL tests pull digest-pinned images.
