//! Canonical cross-backend sort keys backed by managed binary shadow columns.
//!
//! A field annotated with `#[graphql_orm(sort_normalizer = N)]` maintains a
//! hidden binary shadow column (`<db_column>__sort` by default, or
//! `sort_column = "..."`) whose bytes order lexicographically across SQLite
//! (`BLOB`), PostgreSQL (`BYTEA`), and SQL Server (`VARBINARY(n)`).

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::WriteBackend;
use super::core::{BackupValueKind, EntityMetadata, FieldMetadata, SqlValue, TransactionMode};
use super::dialect::{DatabaseBackend, SqlDialect};
use super::query::{
    DatabaseEntity, FilterExpression, FromSqlRow, PaginationRequest, SelectLock, SortExpression,
    render_select_query_parts,
};
use std::net::IpAddr;

/// Canonical, byte-comparable ordering key for a persisted field.
///
/// # Contract
///
/// Implementations must satisfy all of the following properties:
///
/// - **Total**: [`Self::sort_key`] returns a key for every possible input and
///   never panics. Unparseable or out-of-domain inputs must map to a
///   deterministic fallback key so that `shadow IS NULL` holds if and only if
///   the source column `IS NULL`.
/// - **Pure and deterministic**: output depends solely on `value`—never on
///   locale, clock, environment, hash seed, or allocation order.
/// - **Versioned and stable**: changing the byte output for any input requires
///   a host-run [`crate::db::Database::rebuild_sort_keys`] pass (and bumping
///   [`Self::ID`] for diagnostics).
/// - **Bounded, non-empty length**: [`Self::MAX_LEN`] must be in `1..=256`,
///   which selects the bounded `VARBINARY(n)` bucket on SQL Server. Every
///   returned key must be non-empty (`1..=MAX_LEN` bytes) so non-null keys
///   remain distinguishable from SQL Server zero-padded comparisons. Keys
///   longer than `Self::MAX_LEN` are truncated by the ORM; truncation may
///   introduce ties, which keyset pagination resolves safely via the
///   primary-key tiebreaker.
/// - **SQL Server binary-padding parity**: SQL Server compares `VARBINARY`
///   values of different lengths by right-padding the shorter value with `0x00`
///   bytes (so `0x01 == 0x0100`). To preserve exact cross-backend ordering
///   parity, keys within one comparable kind should be fixed-width or avoid
///   trailing `0x00` bytes.
pub trait SortNormalizer<T: ?Sized = str>: 'static {
    /// Stable identifier for diagnostics and reports, e.g.
    /// `"graphql_orm.ip_addr.v1"`.
    const ID: &'static str;

    /// Upper bound on key length in bytes, in `1..=256`.
    ///
    /// Selects the SQL Server `VARBINARY(n)` bucket (`16`, `32`, `64`, `128`,
    /// or `256`).
    const MAX_LEN: usize;

    /// Compute the canonical byte-comparable sort key for `value`.
    fn sort_key(value: &T) -> Vec<u8>;
}

/// Built-in [`SortNormalizer`] for text IPv4 and IPv6 addresses.
///
/// Orders all valid IPv4 addresses numerically before all valid IPv6 addresses,
/// matching Rust's [`std::net::IpAddr`] `Ord` implementation and PostgreSQL
/// `inet` family ordering. Unparseable strings sort after all valid addresses
/// in raw UTF-8 byte order.
///
/// # Stable wire format (`graphql_orm.ip_addr.v1`)
///
/// External writers targeting `ExternalReadOnly` schemas can reproduce identical
/// shadow keys using this specification:
///
/// - **Valid IPv4** (parsed strictly via `str::parse::<std::net::IpAddr>()`):
///   `0x04 || 4-byte big-endian IPv4 octets` (5 bytes total).
/// - **Valid IPv6** (parsed strictly via `str::parse::<std::net::IpAddr>()`):
///   `0x06 || 16-byte big-endian IPv6 octets` (17 bytes total). IPv4-mapped
///   IPv6 addresses (`::ffff:192.0.2.1`) remain in the IPv6 family (`0x06`).
/// - **Unparseable text** (including leading-zero octets, zone IDs such as
///   `fe80::1%eth0`, CIDR suffixes, surrounding whitespace, or empty string):
///   `0xFF || raw UTF-8 bytes truncated to 63 bytes` (1..=64 bytes total;
///   `""` encodes to `[0xFF]`).
/// - **SQL `NULL`**: stored as SQL `NULL` (not invoked).
/// - **Maximum key length**: `64` bytes (`BLOB` on SQLite, `BYTEA` on
///   PostgreSQL, `VARBINARY(64)` on SQL Server).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IpAddrSortNormalizer;

impl SortNormalizer<str> for IpAddrSortNormalizer {
    const ID: &'static str = "graphql_orm.ip_addr.v1";
    const MAX_LEN: usize = 64;

    fn sort_key(value: &str) -> Vec<u8> {
        match value.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => {
                let mut key = Vec::with_capacity(5);
                key.push(0x04);
                key.extend_from_slice(&v4.octets());
                key
            }
            Ok(IpAddr::V6(v6)) => {
                let mut key = Vec::with_capacity(17);
                key.push(0x06);
                key.extend_from_slice(&v6.octets());
                key
            }
            Err(_) => {
                let raw = value.as_bytes();
                let take = raw.len().min(Self::MAX_LEN - 1);
                let mut key = Vec::with_capacity(1 + take);
                key.push(0xFF);
                key.extend_from_slice(&raw[..take]);
                key
            }
        }
    }
}

/// Select the static SQL column type for a binary sort-key shadow column.
#[doc(hidden)]
pub const fn __sort_key_sql_type(backend: DatabaseBackend, max_len: usize) -> &'static str {
    match backend {
        DatabaseBackend::Sqlite => "BLOB",
        DatabaseBackend::Postgres => "BYTEA",
        DatabaseBackend::Mssql | DatabaseBackend::Mysql => {
            if max_len <= 16 {
                "VARBINARY(16)"
            } else if max_len <= 32 {
                "VARBINARY(32)"
            } else if max_len <= 64 {
                "VARBINARY(64)"
            } else if max_len <= 128 {
                "VARBINARY(128)"
            } else {
                "VARBINARY(256)"
            }
        }
    }
}

/// Compute and length-bound a canonical sort key for `value`.
#[doc(hidden)]
pub fn __compute_sort_key<N: SortNormalizer<str>>(value: &str) -> Vec<u8> {
    let mut key = N::sort_key(value);
    debug_assert!(
        !key.is_empty(),
        "SortNormalizer `{}` returned an empty sort key; keys must be 1..=MAX_LEN bytes",
        N::ID,
    );
    let max_len = N::MAX_LEN.min(256);
    if key.len() > max_len {
        key.truncate(max_len);
    }
    key
}

/// Returns `true` when `field` is the hidden binary sort-key shadow column
/// paired with a persisted source column on `metadata`.
#[doc(hidden)]
pub fn __is_sort_key_shadow_field(metadata: &EntityMetadata, field: &FieldMetadata) -> bool {
    field.api_name.is_empty()
        && !field.is_readable
        && field.logical_type == BackupValueKind::Bytes
        && metadata
            .fields
            .iter()
            .any(|source| source.rust_name == field.rust_name && source.name != field.name)
}

/// Returns the physical column name of the sort-key shadow column paired with
/// `source_column` on `metadata`, if any.
#[doc(hidden)]
pub fn __sort_key_shadow_column_for<'a>(
    metadata: &'a EntityMetadata,
    source_column: &str,
) -> Option<&'a str> {
    let source = metadata.fields.iter().find(|field| {
        field.name == source_column && !__is_sort_key_shadow_field(metadata, field)
    })?;
    metadata
        .fields
        .iter()
        .find(|field| {
            field.rust_name == source.rust_name
                && field.name != source.name
                && __is_sort_key_shadow_field(metadata, field)
        })
        .map(|shadow| shadow.name)
}

/// Compute a nullable binary [`SqlValue`] bind for an `Option<String>` source.
#[doc(hidden)]
pub fn __sort_key_sql_value<N: SortNormalizer<str>>(value: Option<&str>) -> SqlValue {
    match value {
        Some(text) => SqlValue::Bytes(__compute_sort_key::<N>(text)),
        None => SqlValue::BytesNull,
    }
}

/// Compute a non-null binary [`SqlValue`] bind for a `String` source.
#[doc(hidden)]
pub fn __sort_key_sql_value_non_null<N: SortNormalizer<str>>(value: &str) -> SqlValue {
    SqlValue::Bytes(__compute_sort_key::<N>(value))
}

/// Static declaration of one managed binary sort-key shadow column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortKeyColumn {
    /// Physical database column name of the source text column.
    pub source: &'static str,
    /// Physical database column name of the binary shadow column.
    pub shadow: &'static str,
    /// Stable identifier of the [`SortNormalizer`] (`N::ID`).
    pub normalizer_id: &'static str,
    /// Configured upper bound on key length in bytes (`N::MAX_LEN`).
    pub max_len: usize,
}

/// Persisted entity that declares one or more `#[graphql_orm(sort_normalizer = ...)]` fields.
///
/// Generated automatically by `#[derive(GraphQLEntity)]` and
/// `#[derive(RepositoryEntity)]` only for entities that declare at least one
/// sort normalizer.
pub trait SortKeyedEntity: DatabaseEntity {
    /// Managed sort-key shadow columns declared on this entity.
    const SORT_KEYS: &'static [SortKeyColumn];

    /// Recompute `(shadow_column, SqlValue)` bindings from the decoded entity.
    #[doc(hidden)]
    fn __gom_sort_key_binds(&self) -> Vec<(&'static str, SqlValue)>;

    /// Extract primary-key bindings in [`DatabaseEntity::PRIMARY_KEYS`] order.
    #[doc(hidden)]
    fn __gom_sort_key_primary_key_values(&self) -> crate::Result<Vec<SqlValue>>;
}

/// Options controlling [`crate::db::Database::rebuild_sort_keys`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortKeyRebuildOptions {
    /// Maximum number of rows scanned per batch transaction (clamped to `>= 1`).
    pub batch_size: u32,
    /// When `true`, scan and count mismatches without taking row write locks
    /// or issuing `UPDATE` statements.
    pub dry_run: bool,
}

impl Default for SortKeyRebuildOptions {
    fn default() -> Self {
        Self {
            batch_size: 500,
            dry_run: false,
        }
    }
}

/// Summary returned by [`crate::db::Database::rebuild_sort_keys`] and
/// [`crate::db::Database::verify_sort_keys`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SortKeyRebuildReport {
    /// Total number of rows scanned across all batches.
    pub scanned: u64,
    /// Number of rows whose stored shadow key(s) differed from recomputed keys.
    pub mismatched: u64,
    /// Number of rows updated (`0` when `dry_run` is `true`).
    pub updated: u64,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
fn build_pk_keyset_after_filter(
    dialect: DatabaseBackend,
    primary_keys: &[&str],
    cursor: &[SqlValue],
) -> FilterExpression {
    let mut branches = Vec::with_capacity(primary_keys.len());
    for pivot in 0..primary_keys.len() {
        let mut clauses = Vec::with_capacity(pivot + 1);
        let mut values = Vec::with_capacity(pivot + 1);
        for eq_index in 0..pivot {
            let col = dialect.render_identifier_path(primary_keys[eq_index]);
            clauses.push(format!("{col} = ?"));
            values.push(cursor[eq_index].clone());
        }
        let pivot_col = dialect.render_identifier_path(primary_keys[pivot]);
        clauses.push(format!("{pivot_col} > ?"));
        values.push(cursor[pivot].clone());
        let clause = if clauses.len() == 1 {
            clauses.remove(0)
        } else {
            format!("({})", clauses.join(" AND "))
        };
        branches.push(FilterExpression::trusted_fragment(clause, values));
    }
    if branches.len() == 1 {
        branches.remove(0)
    } else {
        FilterExpression::Or(branches)
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
fn expected_bytes_for_sql_value(value: &SqlValue) -> crate::Result<Option<&[u8]>> {
    match value {
        SqlValue::Bytes(bytes) => Ok(Some(bytes.as_slice())),
        SqlValue::BytesNull | SqlValue::Null => Ok(None),
        other => Err(sqlx::Error::Protocol(format!(
            "sort key normalizer produced unexpected bind value: {other:?}"
        ))),
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<B: WriteBackend> crate::db::Database<B> {
    /// Recompute and backfill all managed sort-key shadow columns for `T`.
    ///
    /// Walks rows in primary-key order in batches of `options.batch_size`.
    /// When `options.dry_run` is `false`, each batch runs inside a single
    /// transaction using the backend's write-decision row lock (`BEGIN
    /// IMMEDIATE` on SQLite, `FOR UPDATE` on PostgreSQL, `WITH (UPDLOCK,
    /// HOLDLOCK)` on SQL Server) and updates only rows whose stored shadow
    /// bytes differ from the recomputed keys.
    ///
    /// This is a trusted host-maintenance operation that bypasses GraphQL and
    /// row policies. Writing (`dry_run == false`) requires a
    /// [`super::core::SchemaPolicy`] that permits entity writes (it is refused
    /// under [`super::core::SchemaPolicy::ExternalReadOnly`]); `dry_run == true`
    /// is permitted under every schema policy.
    ///
    /// # Errors
    ///
    /// Returns an error if writing is refused by the active or entity
    /// [`super::core::SchemaPolicy`], if the table lacks primary keys, or if
    /// any database read, decode, or update fails.
    pub async fn rebuild_sort_keys<T>(
        &self,
        options: SortKeyRebuildOptions,
    ) -> crate::Result<SortKeyRebuildReport>
    where
        T: SortKeyedEntity + FromSqlRow<B> + Send + Sync + 'static,
    {
        if T::SORT_KEYS.is_empty() {
            return Ok(SortKeyRebuildReport::default());
        }
        if T::PRIMARY_KEYS.is_empty() {
            return Err(sqlx::Error::Protocol(
                "SortKeyedEntity requires at least one primary key column".to_string(),
            ));
        }
        if !options.dry_run
            && (!self.schema_policy().allows_entity_writes()
                || T::SCHEMA_POLICY.is_some_and(|policy| !policy.allows_entity_writes()))
        {
            return Err(sqlx::Error::Protocol(format!(
                "rebuild_sort_keys refused for `{}`: schema policy `{}` does not allow entity writes",
                T::TABLE_NAME,
                T::SCHEMA_POLICY
                    .filter(|policy| !policy.allows_entity_writes())
                    .unwrap_or_else(|| self.schema_policy())
            )));
        }

        let dialect = B::DIALECT;
        let batch_size = i64::from(options.batch_size.max(1));
        let mut select_columns: Vec<String> = T::column_names()
            .iter()
            .map(|col| (*col).to_string())
            .collect();
        let mut shadow_aliases = Vec::with_capacity(T::SORT_KEYS.len());
        for (index, key_col) in T::SORT_KEYS.iter().enumerate() {
            let alias = format!("__gom_sk_{index}");
            select_columns.push(format!(
                "{} AS {alias}",
                dialect.quote_identifier_path(key_col.shadow)
            ));
            shadow_aliases.push(alias);
        }

        let sorts: Vec<SortExpression> = T::PRIMARY_KEYS
            .iter()
            .map(|pk| {
                SortExpression::unbound(format!("{} ASC", dialect.render_identifier_path(pk)))
            })
            .collect();
        let pagination = PaginationRequest {
            limit: Some(batch_size),
            offset: 0,
        };
        let table_sql = dialect.render_identifier_path(T::TABLE_NAME);

        let mut report = SortKeyRebuildReport::default();
        let mut last_pk: Option<Vec<SqlValue>> = None;

        loop {
            let filter = last_pk
                .as_ref()
                .map(|cursor| build_pk_keyset_after_filter(dialect, T::PRIMARY_KEYS, cursor));
            let lock = if options.dry_run {
                SelectLock::None
            } else {
                SelectLock::WriteDecision
            };
            let rendered = render_select_query_parts(
                dialect,
                T::TABLE_NAME,
                &select_columns,
                filter.as_ref(),
                &sorts,
                Some(&pagination),
                false,
                lock,
            );

            if options.dry_run {
                let rows = B::fetch_rows(self.pool(), &rendered.sql, &rendered.values).await?;
                let row_count = rows.len() as i64;
                for row in &rows {
                    let entity = T::from_row(row)?;
                    let pk_values = entity.__gom_sort_key_primary_key_values()?;
                    if pk_values.len() != T::PRIMARY_KEYS.len() {
                        return Err(sqlx::Error::Protocol(
                            "SortKeyedEntity primary key value count mismatch".to_string(),
                        ));
                    }
                    let expected_binds = entity.__gom_sort_key_binds();
                    let mut row_mismatched = false;
                    for ((key_col, alias), (bind_col, expected_val)) in T::SORT_KEYS
                        .iter()
                        .zip(&shadow_aliases)
                        .zip(&expected_binds)
                    {
                        debug_assert_eq!(key_col.shadow, *bind_col);
                        let stored = B::try_get_optional_bytes(row, alias)?;
                        let expected = expected_bytes_for_sql_value(expected_val)?;
                        if stored.as_deref() != expected {
                            row_mismatched = true;
                            break;
                        }
                    }
                    report.scanned += 1;
                    if row_mismatched {
                        report.mismatched += 1;
                    }
                    last_pk = Some(pk_values);
                }
                if row_count < batch_size {
                    break;
                }
            } else {
                let tx_mode = if dialect == DatabaseBackend::Sqlite {
                    TransactionMode::StateMachine
                } else {
                    TransactionMode::Default
                };
                struct SortKeyBatchStep {
                    scanned: u64,
                    mismatched: u64,
                    updated: u64,
                    last_pk: Option<Vec<SqlValue>>,
                    row_count: i64,
                }
                let mut lease = B::acquire_write_lease(self.pool(), tx_mode, false).await?;
                let (step_result, clean) = {
                    let mut tx =
                        B::begin_on_write_lease(self.pool(), &mut lease, tx_mode, false).await?;
                    let step: crate::Result<SortKeyBatchStep> = async {
                        let rows =
                            B::fetch_rows_in_transaction(&mut tx, &rendered.sql, &rendered.values)
                                .await?;
                        let row_count = rows.len() as i64;
                        let mut scanned = 0u64;
                        let mut mismatched = 0u64;
                        let mut updated = 0u64;
                        let mut batch_last_pk = None;
                        for row in &rows {
                            let entity = T::from_row(row)?;
                            let pk_values = entity.__gom_sort_key_primary_key_values()?;
                            if pk_values.len() != T::PRIMARY_KEYS.len() {
                                return Err(sqlx::Error::Protocol(
                                    "SortKeyedEntity primary key value count mismatch".to_string(),
                                ));
                            }
                            let expected_binds = entity.__gom_sort_key_binds();
                            let mut mismatched_updates: Vec<(&'static str, SqlValue)> = Vec::new();
                            for ((key_col, alias), (bind_col, expected_val)) in
                                T::SORT_KEYS.iter().zip(&shadow_aliases).zip(expected_binds)
                            {
                                debug_assert_eq!(key_col.shadow, bind_col);
                                let stored = B::try_get_optional_bytes(row, alias)?;
                                let expected = expected_bytes_for_sql_value(&expected_val)?;
                                if stored.as_deref() != expected {
                                    mismatched_updates.push((key_col.shadow, expected_val));
                                }
                            }
                            scanned += 1;
                            if !mismatched_updates.is_empty() {
                                mismatched += 1;
                                let mut next_param = 1usize;
                                let mut set_clauses = Vec::with_capacity(mismatched_updates.len());
                                let mut update_values =
                                    Vec::with_capacity(mismatched_updates.len() + pk_values.len());
                                for (shadow_col, value) in mismatched_updates {
                                    let placeholder = dialect.placeholder(next_param);
                                    next_param += 1;
                                    set_clauses.push(format!(
                                        "{} = {placeholder}",
                                        dialect.quote_identifier_path(shadow_col)
                                    ));
                                    update_values.push(value);
                                }
                                let mut where_clauses = Vec::with_capacity(T::PRIMARY_KEYS.len());
                                for (pk_col, pk_val) in T::PRIMARY_KEYS.iter().zip(&pk_values) {
                                    let placeholder = dialect.placeholder(next_param);
                                    next_param += 1;
                                    where_clauses.push(format!(
                                        "{} = {placeholder}",
                                        dialect.render_identifier_path(pk_col)
                                    ));
                                    update_values.push(pk_val.clone());
                                }
                                let update_sql = format!(
                                    "UPDATE {table_sql} SET {} WHERE {}",
                                    set_clauses.join(", "),
                                    where_clauses.join(" AND ")
                                );
                                B::execute_in_transaction(&mut tx, &update_sql, &update_values)
                                    .await?;
                                updated += 1;
                            }
                            batch_last_pk = Some(pk_values);
                        }
                        Ok(SortKeyBatchStep {
                            scanned,
                            mismatched,
                            updated,
                            last_pk: batch_last_pk,
                            row_count,
                        })
                    }
                    .await;
                    match step {
                        Ok(values) => match B::commit_write_transaction(tx).await {
                            Ok(()) => (Ok(values), true),
                            Err(error) => (Err(error), false),
                        },
                        Err(error) => {
                            let rollback = B::rollback_write_transaction(tx).await;
                            let clean = rollback.is_ok();
                            crate::db::log_failed_rollback(rollback);
                            (Err(error), clean)
                        }
                    }
                };
                lease.finish(clean).await;
                let batch = step_result?;
                report.scanned += batch.scanned;
                report.mismatched += batch.mismatched;
                report.updated += batch.updated;
                if let Some(pk) = batch.last_pk {
                    last_pk = Some(pk);
                }
                if batch.row_count < batch_size {
                    break;
                }
            }
        }

        Ok(report)
    }

    /// Verify that all stored sort-key shadow columns for `T` match recomputed keys.
    ///
    /// Runs [`Self::rebuild_sort_keys`] with `dry_run: true`, so it never takes
    /// write locks or mutates rows and is allowed under every
    /// [`super::core::SchemaPolicy`], including
    /// [`super::core::SchemaPolicy::ExternalReadOnly`].
    ///
    /// This performs a full table scan and is intended for deploy checks and
    /// CI rather than per-request use.
    ///
    /// # Errors
    ///
    /// Propagates database read or row decode errors.
    pub async fn verify_sort_keys<T>(&self) -> crate::Result<SortKeyRebuildReport>
    where
        T: SortKeyedEntity + FromSqlRow<B> + Send + Sync + 'static,
    {
        self.rebuild_sort_keys::<T>(SortKeyRebuildOptions {
            dry_run: true,
            ..SortKeyRebuildOptions::default()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn ip_addr_sort_normalizer_vectors() {
        assert_eq!(IpAddrSortNormalizer::ID, "graphql_orm.ip_addr.v1");
        assert_eq!(IpAddrSortNormalizer::MAX_LEN, 64);

        let v4_1 = IpAddrSortNormalizer::sort_key("192.0.2.1");
        let v4_2 = IpAddrSortNormalizer::sort_key("192.0.2.2");
        let v4_100 = IpAddrSortNormalizer::sort_key("192.0.2.100");
        let v4_104 = IpAddrSortNormalizer::sort_key("192.0.2.104");
        assert_eq!(v4_1, vec![0x04, 192, 0, 2, 1]);
        assert_eq!(v4_2, vec![0x04, 192, 0, 2, 2]);
        assert_eq!(v4_100, vec![0x04, 192, 0, 2, 100]);
        assert_eq!(v4_104, vec![0x04, 192, 0, 2, 104]);
        assert!(v4_1 < v4_2 && v4_2 < v4_100 && v4_100 < v4_104);

        // Equivalent IPv6 textual forms collapse to one canonical key.
        let v6_a = IpAddrSortNormalizer::sort_key("2001:db8::1");
        let v6_b = IpAddrSortNormalizer::sort_key("2001:0db8::0001");
        let v6_c = IpAddrSortNormalizer::sort_key("2001:DB8:0:0:0:0:0:1");
        assert_eq!(v6_a.len(), 17);
        assert_eq!(v6_a[0], 0x06);
        assert_eq!(v6_a, v6_b);
        assert_eq!(v6_b, v6_c);

        // All IPv4 sort before all IPv6, including IPv4-mapped IPv6.
        let v4_max = IpAddrSortNormalizer::sort_key("255.255.255.255");
        let v6_min = IpAddrSortNormalizer::sort_key("::");
        let v4_mapped_v6 = IpAddrSortNormalizer::sort_key("::ffff:192.0.2.1");
        assert!(v4_max < v6_min);
        assert_eq!(v4_mapped_v6[0], 0x06);
        assert_eq!(v4_mapped_v6.len(), 17);
        assert!(v4_max < v4_mapped_v6);

        // Unparseable values take the 0xFF fallback, sorted after all valid addresses.
        let v6_max = IpAddrSortNormalizer::sort_key("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff");
        for fallback_input in [
            "",
            "not-an-ip",
            "192.0.2.1/24",
            "fe80::1%eth0",
            "010.0.0.1",
            " 192.0.2.1 ",
        ] {
            let key = IpAddrSortNormalizer::sort_key(fallback_input);
            assert_eq!(key[0], 0xFF, "expected fallback for `{fallback_input}`");
            assert!(v6_max < key, "fallback must sort after valid IPv6");
        }
        assert_eq!(IpAddrSortNormalizer::sort_key(""), vec![0xFF]);

        // Long garbage truncates cleanly to MAX_LEN (64 bytes).
        let long_garbage = "z".repeat(200);
        let long_key = IpAddrSortNormalizer::sort_key(&long_garbage);
        assert_eq!(long_key.len(), 64);
        assert_eq!(long_key[0], 0xFF);
        assert!(long_key[1..].iter().all(|&b| b == b'z'));
    }

    #[test]
    fn ip_addr_sort_key_order_matches_ipaddr_cmp_and_prefix_disjoint() {
        // Deterministic pseudo-random generator (xorshift64*) for property coverage.
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            state.wrapping_mul(0x2545_F491_4F6C_DD1D)
        };

        let mut addrs: Vec<IpAddr> = vec![
            IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 100)),
            IpAddr::V4(Ipv4Addr::new(255, 255, 255, 255)),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc000, 0x0201)),
            IpAddr::V6(Ipv6Addr::from([0xFF; 16])),
        ];
        for _ in 0..200 {
            let v4 = Ipv4Addr::from(next_u64() as u32);
            addrs.push(IpAddr::V4(v4));
            let hi = u128::from(next_u64());
            let lo = u128::from(next_u64());
            addrs.push(IpAddr::V6(Ipv6Addr::from((hi << 64) | lo)));
        }

        let keys: Vec<(IpAddr, Vec<u8>)> = addrs
            .into_iter()
            .map(|ip| {
                let key = IpAddrSortNormalizer::sort_key(&ip.to_string());
                (ip, key)
            })
            .collect();

        for (ip_a, key_a) in &keys {
            for (ip_b, key_b) in &keys {
                assert_eq!(
                    key_a.cmp(key_b),
                    ip_a.cmp(ip_b),
                    "key order mismatch for {ip_a} vs {ip_b}"
                );
            }
        }

        // Prefix disjointness: tag bytes 0x04, 0x06, 0xFF are distinct so no key
        // of one kind can ever be a prefix of another kind.
        for (_, valid_key) in &keys {
            assert!(matches!(valid_key[0], 0x04 | 0x06));
            let fallback = IpAddrSortNormalizer::sort_key("fallback");
            assert_ne!(valid_key[0], fallback[0]);
            assert!(valid_key < &fallback);
        }
    }

    #[test]
    fn sort_key_sql_type_buckets() {
        assert_eq!(__sort_key_sql_type(DatabaseBackend::Sqlite, 16), "BLOB");
        assert_eq!(__sort_key_sql_type(DatabaseBackend::Sqlite, 256), "BLOB");
        assert_eq!(__sort_key_sql_type(DatabaseBackend::Postgres, 16), "BYTEA");
        assert_eq!(__sort_key_sql_type(DatabaseBackend::Postgres, 64), "BYTEA");
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 1),
            "VARBINARY(16)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 16),
            "VARBINARY(16)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 17),
            "VARBINARY(32)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 32),
            "VARBINARY(32)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 64),
            "VARBINARY(64)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 65),
            "VARBINARY(128)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 128),
            "VARBINARY(128)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 129),
            "VARBINARY(256)"
        );
        assert_eq!(
            __sort_key_sql_type(DatabaseBackend::Mssql, 256),
            "VARBINARY(256)"
        );
    }

    #[test]
    fn compute_sort_key_truncates_to_max_len() {
        struct ShortNormalizer;
        impl SortNormalizer<str> for ShortNormalizer {
            const ID: &'static str = "test.short.v1";
            const MAX_LEN: usize = 4;
            fn sort_key(value: &str) -> Vec<u8> {
                value.as_bytes().to_vec()
            }
        }
        assert_eq!(__compute_sort_key::<ShortNormalizer>("abcdefgh"), b"abcd");
        assert_eq!(
            __sort_key_sql_value::<ShortNormalizer>(None),
            SqlValue::BytesNull
        );
        assert_eq!(
            __sort_key_sql_value::<ShortNormalizer>(Some("abcdef")),
            SqlValue::Bytes(b"abcd".to_vec())
        );
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "returned an empty sort key")]
    fn compute_sort_key_debug_asserts_non_empty() {
        struct EmptyNormalizer;
        impl SortNormalizer<str> for EmptyNormalizer {
            const ID: &'static str = "test.empty.v1";
            const MAX_LEN: usize = 16;
            fn sort_key(_value: &str) -> Vec<u8> {
                Vec::new()
            }
        }
        let _ = __compute_sort_key::<EmptyNormalizer>("anything");
    }
}
