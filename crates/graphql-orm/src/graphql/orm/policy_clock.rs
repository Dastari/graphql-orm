//! Bounded, server-supplied request clock for derived scalar expressions and
//! cursor-pinned pagination.

use super::{DatabaseBackend, SqlDialect, SqlValue};
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Earliest UTC timestamp representable by [`PolicyClock`] (`0001-01-01T00:00:00Z`).
pub const POLICY_CLOCK_MIN_UNIX_SECONDS: i64 = -62_135_596_800;
/// Latest UTC timestamp representable by [`PolicyClock`] (`9999-12-31T23:59:59Z`).
pub const POLICY_CLOCK_MAX_UNIX_SECONDS: i64 = 253_402_300_799;
/// Maximum number of items accepted in a generated derived-scalar `inList` or
/// `notIn` filter operand.
pub const MAX_DERIVED_FILTER_LIST_LEN: usize = 1000;

/// Why a [`PolicyClock`] value could not be constructed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PolicyClockError {
    /// Timestamp lies outside the portable UTC range `0001-01-01T00:00:00Z..=9999-12-31T23:59:59.999999Z`,
    /// or sub-second microseconds are `>= 1_000_000`.
    OutOfRange,
    /// Input text could not be parsed as an RFC 3339 timestamp.
    InvalidFormat,
}

impl std::fmt::Display for PolicyClockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OutOfRange => "policy clock timestamp is outside the portable UTC range",
            Self::InvalidFormat => "policy clock timestamp is not valid RFC 3339",
        })
    }
}

impl std::error::Error for PolicyClockError {}

/// A bounded, server-supplied request timestamp used by clock-dependent derived
/// scalar expressions and cursor-pinned authorized pagination.
///
/// Hosts construct one `PolicyClock` per request (for example via
/// [`PolicyClock::now`]) and attach it to the GraphQL request context
/// (`Request::data(clock)`) or query builder (`EntityQuery::with_policy_clock`).
/// Never construct a `PolicyClock` from GraphQL arguments, client headers, or
/// unauthenticated cursor payloads.
///
/// Stored at microsecond resolution inside the portable UTC range
/// `0001-01-01T00:00:00.000000Z..=9999-12-31T23:59:59.999999Z` so every
/// supported backend (SQLite, PostgreSQL, and SQL Server) preserves the exact
/// instant without loss or collation drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PolicyClock {
    unix_seconds: i64,
    subsec_micros: u32,
}

impl PolicyClock {
    /// Capture the current server wall clock, truncated to microseconds.
    pub fn now() -> Self {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(elapsed) => {
                let secs = i64::try_from(elapsed.as_secs())
                    .unwrap_or(POLICY_CLOCK_MAX_UNIX_SECONDS)
                    .clamp(POLICY_CLOCK_MIN_UNIX_SECONDS, POLICY_CLOCK_MAX_UNIX_SECONDS);
                let micros = elapsed.subsec_micros();
                Self {
                    unix_seconds: secs,
                    subsec_micros: micros,
                }
            }
            Err(before) => {
                let dur = before.duration();
                let whole = i64::try_from(dur.as_secs()).unwrap_or(i64::MAX);
                let sub_micros = dur.subsec_micros();
                let (secs, micros) = if sub_micros == 0 {
                    (whole.saturating_neg(), 0)
                } else {
                    (
                        whole.saturating_add(1).saturating_neg(),
                        1_000_000 - sub_micros,
                    )
                };
                let secs = secs.clamp(POLICY_CLOCK_MIN_UNIX_SECONDS, POLICY_CLOCK_MAX_UNIX_SECONDS);
                Self {
                    unix_seconds: secs,
                    subsec_micros: micros,
                }
            }
        }
    }

    /// Construct a clock from exact UTC Unix seconds and microsecond fraction.
    pub const fn from_parts(
        unix_seconds: i64,
        subsec_micros: u32,
    ) -> Result<Self, PolicyClockError> {
        if unix_seconds < POLICY_CLOCK_MIN_UNIX_SECONDS
            || unix_seconds > POLICY_CLOCK_MAX_UNIX_SECONDS
            || subsec_micros >= 1_000_000
        {
            return Err(PolicyClockError::OutOfRange);
        }
        Ok(Self {
            unix_seconds,
            subsec_micros,
        })
    }

    /// Construct a clock from whole Unix epoch seconds.
    pub const fn from_unix_seconds(unix_seconds: i64) -> Result<Self, PolicyClockError> {
        Self::from_parts(unix_seconds, 0)
    }

    /// Construct a clock from Unix epoch milliseconds.
    pub const fn from_unix_millis(unix_millis: i64) -> Result<Self, PolicyClockError> {
        let seconds = unix_millis.div_euclid(1_000);
        let millis = unix_millis.rem_euclid(1_000) as u32;
        Self::from_parts(seconds, millis * 1_000)
    }

    /// Construct a clock from Unix epoch microseconds.
    pub const fn from_unix_micros(unix_micros: i64) -> Result<Self, PolicyClockError> {
        let seconds = unix_micros.div_euclid(1_000_000);
        let micros = unix_micros.rem_euclid(1_000_000) as u32;
        Self::from_parts(seconds, micros)
    }

    /// Construct a clock from a `chrono::DateTime<chrono::Utc>`, truncating
    /// sub-microsecond nanoseconds.
    pub fn from_chrono_utc(value: chrono::DateTime<chrono::Utc>) -> Result<Self, PolicyClockError> {
        let micros = (value.timestamp_subsec_nanos() / 1_000).min(999_999);
        Self::from_parts(value.timestamp(), micros)
    }

    /// Construct a clock from a `time::OffsetDateTime`, truncating sub-microsecond
    /// nanoseconds.
    #[cfg(feature = "time")]
    pub fn from_offset_datetime(value: time::OffsetDateTime) -> Result<Self, PolicyClockError> {
        Self::from_parts(value.unix_timestamp(), value.microsecond())
    }

    /// Parse an RFC 3339 timestamp into a [`PolicyClock`].
    pub fn parse_rfc3339(text: &str) -> Result<Self, PolicyClockError> {
        let parsed = chrono::DateTime::parse_from_rfc3339(text.trim())
            .map_err(|_| PolicyClockError::InvalidFormat)?;
        Self::from_chrono_utc(parsed.to_utc())
    }

    /// Whole seconds since the Unix epoch.
    pub const fn unix_seconds(self) -> i64 {
        self.unix_seconds
    }

    /// Sub-second microseconds (`0..1_000_000`).
    pub const fn subsec_micros(self) -> u32 {
        self.subsec_micros
    }

    /// Whole milliseconds since the Unix epoch (floor).
    pub const fn unix_millis(self) -> i64 {
        self.unix_seconds
            .saturating_mul(1_000)
            .saturating_add((self.subsec_micros / 1_000) as i64)
    }

    /// Whole microseconds since the Unix epoch, if it fits in `i64`.
    pub const fn unix_micros(self) -> Option<i64> {
        match self.unix_seconds.checked_mul(1_000_000) {
            Some(base) => base.checked_add(self.subsec_micros as i64),
            None => None,
        }
    }

    /// Non-negative elapsed duration from `earlier` to `self`, or `None` if
    /// `self < earlier`.
    pub fn duration_since(self, earlier: Self) -> Option<Duration> {
        if self < earlier {
            return None;
        }
        let delta_secs = i128::from(self.unix_seconds) - i128::from(earlier.unix_seconds);
        let delta_micros = i128::from(self.subsec_micros) - i128::from(earlier.subsec_micros);
        let (secs, micros) = if delta_micros < 0 {
            (delta_secs - 1, delta_micros + 1_000_000)
        } else {
            (delta_secs, delta_micros)
        };
        let secs = u64::try_from(secs).ok()?;
        let nanos = u32::try_from(micros * 1_000).ok()?;
        Some(Duration::new(secs, nanos))
    }

    /// Canonical UTC RFC 3339 spelling (`YYYY-MM-DDTHH:MM:SS.ffffffZ`).
    pub fn canonical_utc(self) -> String {
        let dt = self.to_chrono_utc();
        dt.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
    }

    /// Convert to `chrono::DateTime<chrono::Utc>`.
    pub fn to_chrono_utc(self) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp(self.unix_seconds, self.subsec_micros * 1_000)
            .expect("PolicyClock is bounded to valid UTC timestamps")
    }

    /// Convert to `time::OffsetDateTime` in UTC.
    #[cfg(feature = "time")]
    pub fn to_offset_datetime(self) -> time::OffsetDateTime {
        let nanos =
            i128::from(self.unix_seconds) * 1_000_000_000 + i128::from(self.subsec_micros) * 1_000;
        time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
            .expect("PolicyClock is bounded to valid UTC timestamps")
    }

    /// Canonical cursor-fingerprint segment encoding this exact instant.
    pub(crate) fn fingerprint_component(self) -> String {
        format!("{}.{:06}", self.unix_seconds, self.subsec_micros)
    }

    /// Bind value for integer epoch-second columns.
    #[doc(hidden)]
    pub fn to_sql_int(self) -> SqlValue {
        SqlValue::Int(self.unix_seconds)
    }

    /// Bind value for canonical UTC RFC 3339 text columns.
    #[doc(hidden)]
    pub fn to_sql_temporal_text(self) -> SqlValue {
        SqlValue::temporal_text(self.canonical_utc())
    }

    /// Bind value for `chrono::DateTime<chrono::Utc>` columns.
    #[doc(hidden)]
    pub fn to_sql_chrono_utc(self) -> SqlValue {
        SqlValue::from(self.to_chrono_utc())
    }

    /// Bind value for opted-in `time::OffsetDateTime` columns.
    #[cfg(feature = "time")]
    #[doc(hidden)]
    pub fn to_sql_offset_datetime(self) -> SqlValue {
        SqlValue::from(self.to_offset_datetime())
    }
}

std::thread_local! {
    static SCOPED_POLICY_CLOCK: std::cell::Cell<Option<PolicyClock>> =
        const { std::cell::Cell::new(None) };
}

struct ScopedPolicyClockFuture<F> {
    clock: PolicyClock,
    future: std::pin::Pin<Box<F>>,
}

impl<F: std::future::Future> std::future::Future for ScopedPolicyClockFuture<F> {
    type Output = F::Output;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        struct Guard(Option<PolicyClock>);
        impl Drop for Guard {
            fn drop(&mut self) {
                SCOPED_POLICY_CLOCK.with(|cell| cell.set(self.0));
            }
        }
        let previous = SCOPED_POLICY_CLOCK.with(|cell| cell.replace(Some(self.clock)));
        let _guard = Guard(previous);
        self.future.as_mut().poll(cx)
    }
}

/// Evaluate an async block with `clock` bound as the active [`PolicyClock`] for
/// derived scalar getters and nested relation resolvers executed within it.
///
/// The scope is restored whenever the future yields or unwinds, so sibling
/// GraphQL fields and unrelated tasks never observe the pinned clock.
pub async fn with_scoped_policy_clock<F, T>(clock: PolicyClock, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    ScopedPolicyClockFuture {
        clock,
        future: Box::pin(future),
    }
    .await
}

/// Transparent GraphQL output wrapper that resolves an entity node and its
/// nested derived scalar getters / relation fields under a pinned
/// [`PolicyClock`] (typically [`super::AuthorizedClockPage::policy_clock`]).
///
/// Advertises the exact same GraphQL type name and schema definition as `T`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedClockNode<T> {
    node: T,
    clock: PolicyClock,
}

impl<T> PinnedClockNode<T> {
    /// Wrap `node` so GraphQL field resolution uses `clock`.
    pub fn new(node: T, clock: PolicyClock) -> Self {
        Self { node, clock }
    }

    /// The pinned [`PolicyClock`] applied when resolving this node.
    pub const fn policy_clock(&self) -> PolicyClock {
        self.clock
    }

    /// Unwrap the underlying entity value.
    pub fn into_inner(self) -> T {
        self.node
    }
}

impl<T> std::ops::Deref for PinnedClockNode<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.node
    }
}

impl<T: async_graphql::OutputType> async_graphql::OutputType for PinnedClockNode<T> {
    fn type_name() -> std::borrow::Cow<'static, str> {
        T::type_name()
    }

    fn qualified_type_name() -> String {
        T::qualified_type_name()
    }

    fn introspection_type_name(&self) -> std::borrow::Cow<'static, str> {
        self.node.introspection_type_name()
    }

    fn create_type_info(registry: &mut async_graphql::registry::Registry) -> String {
        T::create_type_info(registry)
    }

    async fn resolve(
        &self,
        ctx: &async_graphql::ContextSelectionSet<'_>,
        field: &async_graphql::Positioned<async_graphql::parser::types::Field>,
    ) -> async_graphql::ServerResult<async_graphql::Value> {
        with_scoped_policy_clock(self.clock, self.node.resolve(ctx, field)).await
    }
}

/// Read the active [`PolicyClock`] from a pinned-clock resolution scope (if
/// inside [`PinnedClockNode`] / [`with_scoped_policy_clock`]) or from the
/// GraphQL request context (`Request::data(clock)`).
pub fn policy_clock_from_context(ctx: &async_graphql::Context<'_>) -> Option<PolicyClock> {
    SCOPED_POLICY_CLOCK
        .with(std::cell::Cell::get)
        .or_else(|| ctx.data_opt::<PolicyClock>().copied())
}

/// Read the server-supplied [`PolicyClock`] from a GraphQL request context (or
/// an enclosing [`PinnedClockNode`] / [`with_scoped_policy_clock`] scope).
///
/// Fails closed with `AUTHORIZATION_MISCONFIGURED` when the host did not attach
/// a `PolicyClock`, so a clock-dependent derived scalar never silently falls
/// back to inconsistent wall-clock reads across clauses.
pub fn require_policy_clock(
    ctx: &async_graphql::Context<'_>,
) -> async_graphql::Result<PolicyClock> {
    policy_clock_from_context(ctx).ok_or_else(|| {
        OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
            .with_internal("request PolicyClock is missing for clock-dependent derived scalar")
            .into_graphql_error()
    })
}

/// Error returned when a query requires a `PolicyClock` that was not supplied.
pub(crate) fn missing_policy_clock_sqlx_error() -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
            .with_internal("request PolicyClock is missing for clock-dependent derived scalar"),
    )
}

/// Error returned when two conflicting `PolicyClock` values are attached to the
/// same query.
pub(crate) fn conflicting_policy_clock_sqlx_error() -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
            .with_internal("conflicting PolicyClock values attached to one query"),
    )
}

/// Validate a generated derived-scalar `inList` / `notIn` operand length.
#[doc(hidden)]
pub fn __gom_validate_derived_filter_list(len: usize) -> crate::Result<()> {
    if len > MAX_DERIVED_FILTER_LIST_LEN {
        return Err(crate::graphql::errors::sqlx_error_from_public(
            OrmPublicError::new(OrmErrorCode::InvalidInput)
                .with_internal("derived scalar filter list exceeds maximum length"),
        ));
    }
    Ok(())
}

/// Validate derived-scalar filter list bounds and total parameter budget for
/// the target dialect (keeping SQL Server statements below its 2,100-parameter
/// RPC limit and returning `INVALID_INPUT` instead of a driver error).
#[doc(hidden)]
pub fn __gom_validate_derived_filter_bounds(
    backend: DatabaseBackend,
    expr_bind_count: usize,
    has_eq: bool,
    has_ne: bool,
    in_list_len: Option<usize>,
    not_in_len: Option<usize>,
) -> crate::Result<()> {
    if let Some(len) = in_list_len {
        __gom_validate_derived_filter_list(len)?;
    }
    if let Some(len) = not_in_len {
        __gom_validate_derived_filter_list(len)?;
    }
    let mut total_binds: usize = 0;
    if has_eq {
        total_binds = total_binds.saturating_add(expr_bind_count.saturating_add(1));
    }
    if has_ne {
        total_binds = total_binds.saturating_add(expr_bind_count.saturating_add(1));
    }
    if let Some(len) = in_list_len
        && len > 0
    {
        total_binds = total_binds.saturating_add(expr_bind_count.saturating_add(len));
    }
    if let Some(len) = not_in_len
        && len > 0
    {
        total_binds = total_binds.saturating_add(expr_bind_count.saturating_add(len));
    }
    if total_binds > backend.max_statement_binds() {
        return Err(crate::graphql::errors::sqlx_error_from_public(
            OrmPublicError::new(OrmErrorCode::InvalidInput)
                .with_internal("derived scalar filter exceeds backend bind parameter limit"),
        ));
    }
    Ok(())
}

/// Parse a `DateText` / ISO-8601 / PostgreSQL timestamp string into a UTC
/// instant so Rust derived-scalar evaluation matches SQL timestamp comparisons.
#[doc(hidden)]
pub fn __gom_parse_temporal_instant(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.to_utc());
    }
    let normalized = trimmed
        .strip_suffix(" UTC")
        .map(|prefix| format!("{prefix}Z"))
        .unwrap_or_else(|| trimmed.to_owned());
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f%#z",
        "%Y-%m-%dT%H:%M:%S%.f%#z",
        "%Y-%m-%d %H:%M:%S%#z",
        "%Y-%m-%dT%H:%M:%S%#z",
    ] {
        if let Ok(dt) = chrono::DateTime::parse_from_str(&normalized, fmt) {
            return Some(dt.to_utc());
        }
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(&normalized, fmt) {
            return Some(naive.and_utc());
        }
    }
    None
}

fn mssql_exact_derived_operand(expr: &str) -> String {
    format!("(CONVERT(nvarchar(max), {expr}) + N'.') COLLATE Latin1_General_100_BIN2")
}

/// Render `eq` / `ne` / `inList` / `notIn` conditions against a derived SQL
/// expression whose own bind values are in `expr_binds`.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn __gom_render_derived_eq_in_filter(
    backend: DatabaseBackend,
    expr_sql: &str,
    expr_binds: &[SqlValue],
    eq: Option<SqlValue>,
    ne: Option<SqlValue>,
    in_list: Option<&[SqlValue]>,
    not_in: Option<&[SqlValue]>,
    conditions: &mut Vec<String>,
    values: &mut Vec<SqlValue>,
) {
    if let Some(target) = eq {
        let is_mssql_str =
            backend == DatabaseBackend::Mssql && matches!(target, SqlValue::String(_));
        let rendered = backend.normalize_sql(expr_sql, values.len() + 1);
        values.extend_from_slice(expr_binds);
        let placeholder = backend.placeholder(values.len() + 1);
        values.push(target);
        if is_mssql_str {
            conditions.push(format!(
                "{} = {}",
                mssql_exact_derived_operand(&rendered),
                mssql_exact_derived_operand(&placeholder)
            ));
        } else {
            conditions.push(format!("{rendered} = {placeholder}"));
        }
    }
    if let Some(target) = ne {
        let is_mssql_str =
            backend == DatabaseBackend::Mssql && matches!(target, SqlValue::String(_));
        let rendered = backend.normalize_sql(expr_sql, values.len() + 1);
        values.extend_from_slice(expr_binds);
        let placeholder = backend.placeholder(values.len() + 1);
        values.push(target);
        if is_mssql_str {
            conditions.push(format!(
                "{} <> {}",
                mssql_exact_derived_operand(&rendered),
                mssql_exact_derived_operand(&placeholder)
            ));
        } else {
            conditions.push(format!("{rendered} != {placeholder}"));
        }
    }
    if let Some(list) = in_list {
        if list.is_empty() {
            conditions.push("1 = 0".to_owned());
        } else {
            let is_mssql_str = backend == DatabaseBackend::Mssql
                && list
                    .first()
                    .is_some_and(|v| matches!(v, SqlValue::String(_)));
            let rendered = backend.normalize_sql(expr_sql, values.len() + 1);
            values.extend_from_slice(expr_binds);
            let base = values.len() + 1;
            let placeholders: Vec<String> = (0..list.len())
                .map(|offset| {
                    let ph = backend.placeholder(base + offset);
                    if is_mssql_str {
                        mssql_exact_derived_operand(&ph)
                    } else {
                        ph
                    }
                })
                .collect();
            values.extend_from_slice(list);
            if is_mssql_str {
                conditions.push(format!(
                    "{} IN ({})",
                    mssql_exact_derived_operand(&rendered),
                    placeholders.join(", ")
                ));
            } else {
                conditions.push(format!("{rendered} IN ({})", placeholders.join(", ")));
            }
        }
    }
    if let Some(list) = not_in
        && !list.is_empty()
    {
        let is_mssql_str = backend == DatabaseBackend::Mssql
            && list
                .first()
                .is_some_and(|v| matches!(v, SqlValue::String(_)));
        let rendered = backend.normalize_sql(expr_sql, values.len() + 1);
        values.extend_from_slice(expr_binds);
        let base = values.len() + 1;
        let placeholders: Vec<String> = (0..list.len())
            .map(|offset| {
                let ph = backend.placeholder(base + offset);
                if is_mssql_str {
                    mssql_exact_derived_operand(&ph)
                } else {
                    ph
                }
            })
            .collect();
        values.extend_from_slice(list);
        if is_mssql_str {
            conditions.push(format!(
                "{} NOT IN ({})",
                mssql_exact_derived_operand(&rendered),
                placeholders.join(", ")
            ));
        } else {
            conditions.push(format!("{rendered} NOT IN ({})", placeholders.join(", ")));
        }
    }
}

/// SQL three-valued logical NOT (`None` represents `UNKNOWN`).
#[doc(hidden)]
#[inline]
pub const fn __gom_sql_not(value: Option<bool>) -> Option<bool> {
    match value {
        Some(v) => Some(!v),
        None => None,
    }
}

/// SQL three-valued logical AND (`None` represents `UNKNOWN`).
#[doc(hidden)]
#[inline]
pub const fn __gom_sql_and(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

/// SQL three-valued logical OR (`None` represents `UNKNOWN`).
#[doc(hidden)]
#[inline]
pub const fn __gom_sql_or(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_clock_bounds_and_round_trips() {
        assert_eq!(
            PolicyClock::from_unix_seconds(POLICY_CLOCK_MIN_UNIX_SECONDS - 1),
            Err(PolicyClockError::OutOfRange)
        );
        assert_eq!(
            PolicyClock::from_unix_seconds(POLICY_CLOCK_MAX_UNIX_SECONDS + 1),
            Err(PolicyClockError::OutOfRange)
        );
        assert_eq!(
            PolicyClock::from_parts(0, 1_000_000),
            Err(PolicyClockError::OutOfRange)
        );

        let clock = PolicyClock::parse_rfc3339("2026-12-03T09:15:30.123456Z").unwrap();
        assert_eq!(clock.canonical_utc(), "2026-12-03T09:15:30.123456Z");
        assert_eq!(
            PolicyClock::from_chrono_utc(clock.to_chrono_utc()).unwrap(),
            clock
        );
        assert_eq!(
            PolicyClock::from_unix_micros(clock.unix_micros().unwrap()).unwrap(),
            clock
        );

        let earlier = PolicyClock::from_parts(1_700_000_000, 900_000).unwrap();
        let later = PolicyClock::from_parts(1_700_000_001, 100_000).unwrap();
        assert_eq!(
            later.duration_since(earlier),
            Some(Duration::from_micros(200_000))
        );
        assert_eq!(earlier.duration_since(later), None);

        let pre_epoch = PolicyClock::from_unix_millis(-1).unwrap();
        assert_eq!(pre_epoch.unix_seconds(), -1);
        assert_eq!(pre_epoch.subsec_micros(), 999_000);
    }

    #[test]
    fn three_valued_sql_logic_matches_sql_semantics() {
        assert_eq!(__gom_sql_not(None), None);
        assert_eq!(__gom_sql_not(Some(true)), Some(false));
        assert_eq!(__gom_sql_and(Some(false), None), Some(false));
        assert_eq!(__gom_sql_and(Some(true), None), None);
        assert_eq!(__gom_sql_or(Some(true), None), Some(true));
        assert_eq!(__gom_sql_or(Some(false), None), None);
    }

    #[test]
    fn derived_filter_rendering_pairs_placeholders_and_binds_per_dialect() {
        for backend in [
            DatabaseBackend::Sqlite,
            DatabaseBackend::Postgres,
            DatabaseBackend::Mssql,
        ] {
            let mut conditions = Vec::new();
            let mut values = Vec::new();
            let expr = "(CASE WHEN col <= ? THEN ? ELSE ? END)";
            let expr_binds = [SqlValue::Int(100), SqlValue::Int(1), SqlValue::Int(2)];
            __gom_render_derived_eq_in_filter(
                backend,
                expr,
                &expr_binds,
                Some(SqlValue::Int(1)),
                Some(SqlValue::Int(0)),
                Some(&[SqlValue::Int(1), SqlValue::Int(2)]),
                Some(&[SqlValue::Int(0)]),
                &mut conditions,
                &mut values,
            );
            assert_eq!(conditions.len(), 4);
            // 4 operators * 3 expr binds + 1 (eq) + 1 (ne) + 2 (in) + 1 (not_in) = 17
            assert_eq!(values.len(), 17);
            if backend == DatabaseBackend::Postgres {
                assert!(conditions[0].contains("$1") && conditions[0].contains("= $4"));
                assert!(conditions[2].contains("IN ($12, $13)"));
            } else if backend == DatabaseBackend::Mssql {
                assert!(conditions[0].contains("@P1") && conditions[0].contains("= @P4"));
                assert!(conditions[2].contains("IN (@P12, @P13)"));
            }
        }
    }

    #[test]
    fn mssql_string_derived_filter_preserves_exact_case_and_trailing_spaces() {
        let mut conditions = Vec::new();
        let mut values = Vec::new();
        let expr = "((CASE WHEN col = ? THEN ? ELSE ? END) COLLATE Latin1_General_100_BIN2)";
        let expr_binds = [
            SqlValue::String("a".into()),
            SqlValue::String("live".into()),
            SqlValue::String("dead".into()),
        ];
        __gom_render_derived_eq_in_filter(
            DatabaseBackend::Mssql,
            expr,
            &expr_binds,
            Some(SqlValue::String("live ".into())),
            None,
            Some(&[SqlValue::String("live".into())]),
            None,
            &mut conditions,
            &mut values,
        );
        assert_eq!(conditions.len(), 2);
        assert!(conditions[0].contains("+ N'.') COLLATE Latin1_General_100_BIN2 = (CONVERT(nvarchar(max), @P4) + N'.') COLLATE Latin1_General_100_BIN2"));
        assert!(conditions[1].contains("+ N'.') COLLATE Latin1_General_100_BIN2 IN ((CONVERT(nvarchar(max), @P8) + N'.') COLLATE Latin1_General_100_BIN2)"));
    }

    #[test]
    fn derived_filter_bounds_enforce_mssql_statement_bind_limit() {
        // 1000 + 1000 + 2 * 5 expr binds = 2010 > 2000 on SQL Server -> INVALID_INPUT
        let err = __gom_validate_derived_filter_bounds(
            DatabaseBackend::Mssql,
            5,
            false,
            false,
            Some(1000),
            Some(1000),
        )
        .unwrap_err();
        let gql = crate::graphql::errors::graphql_error_from_sqlx(err);
        assert_eq!(
            gql.extensions.as_ref().and_then(|e| e.get("code")),
            Some(&async_graphql::Value::String("INVALID_INPUT".into()))
        );
        // Same shape fits within PostgreSQL's 32,000 bind budget.
        assert!(
            __gom_validate_derived_filter_bounds(
                DatabaseBackend::Postgres,
                5,
                false,
                false,
                Some(1000),
                Some(1000),
            )
            .is_ok()
        );
    }

    #[test]
    fn parse_temporal_instant_normalizes_backend_timestamp_spellings() {
        let expected = PolicyClock::parse_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .to_chrono_utc();
        for text in [
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:00.000000Z",
            "2026-01-01T01:00:00+01:00",
            "2025-12-31T19:00:00-05:00",
            "2026-01-01 00:00:00+00",
            "2026-01-01 00:00:00 UTC",
            "2026-01-01 00:00:00",
        ] {
            assert_eq!(
                __gom_parse_temporal_instant(text),
                Some(expected),
                "failed to normalize {text}"
            );
        }
        assert_eq!(__gom_parse_temporal_instant(""), None);
        assert_eq!(__gom_parse_temporal_instant("not-a-timestamp"), None);
    }
}
