use crate::AiError;

const DEFAULT_MAX_ROWS_SCANNED: usize = 50_000;
const HARD_MAX_ROWS_SCANNED: usize = 500_000;
const DEFAULT_SCAN_PAGE_SIZE: i64 = 500;
const HARD_MAX_SCAN_PAGE_SIZE: i64 = 2_000;

/// Validated deployment bounds for [`OrmAiUsageRollupService`](super::OrmAiUsageRollupService) scans.
///
/// `max_rows_scanned` bounds the number of **matched** usage rows folded into
/// memory across one rollup query (not raw database rows examined by the
/// storage engine before filter predicates apply). If a query matches more
/// than `max_rows_scanned` rows, the service fails closed with
/// [`AiError::InvalidInput`] rather than returning silently partial totals.
///
/// Note on database indexing: rollup queries always require a bounded
/// `[created_from, created_to)` interval (`<= 366 days`). On SQLite and
/// PostgreSQL, `idx_graphql_orm_ai_usage_entries_scope_created` lets a query
/// with such an interval read only that interval of the requested scope
/// (`scope_kind`, `scope_id`); tenant, principal and provider filters apply to
/// the rows read. SQL Server has no such index, because its scope columns are
/// `NVARCHAR(MAX)` and cannot be index keys: there a query reads the interval
/// across all scopes. Callers of `usage_details` (`aiUsageDetails`) should
/// likewise supply `created_from`/`created_to` on every backend. Without them,
/// each page reads and sorts every matching row of the scope on SQLite and
/// PostgreSQL, and may scan the full table on SQL Server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiUsageRollupLimits {
    max_rows_scanned: usize,
    page_size: i64,
}

impl Default for AiUsageRollupLimits {
    fn default() -> Self {
        Self {
            max_rows_scanned: DEFAULT_MAX_ROWS_SCANNED,
            page_size: DEFAULT_SCAN_PAGE_SIZE,
        }
    }
}

impl AiUsageRollupLimits {
    /// Creates validated rollup scan bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless `max_rows_scanned` is
    /// in `1..=500_000` and `page_size` is in `1..=2_000`.
    pub fn new(max_rows_scanned: usize, page_size: i64) -> Result<Self, AiError> {
        if !(1..=HARD_MAX_ROWS_SCANNED).contains(&max_rows_scanned)
            || !(1..=HARD_MAX_SCAN_PAGE_SIZE).contains(&page_size)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid AI usage rollup limits".to_owned(),
            ));
        }
        Ok(Self {
            max_rows_scanned,
            page_size,
        })
    }

    /// Maximum total matched rows folded across one rollup query before failing
    /// closed.
    pub const fn max_rows_scanned(self) -> usize {
        self.max_rows_scanned
    }

    /// Keyset batch size used while scanning usage tables.
    pub const fn page_size(self) -> i64 {
        self.page_size
    }
}
