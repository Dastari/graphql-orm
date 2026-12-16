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
    #[cfg(feature = "chrono")]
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
        let trimmed = text.trim();
        if !matches!(trimmed.as_bytes().get(10), Some(b'T' | b't' | b' ')) {
            return Err(PolicyClockError::InvalidFormat);
        }
        let parsed =
            time::OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339)
                .map_err(|_| PolicyClockError::InvalidFormat)?;
        Self::from_parts(parsed.unix_timestamp(), parsed.microsecond())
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
        let nanos =
            i128::from(self.unix_seconds) * 1_000_000_000 + i128::from(self.subsec_micros) * 1_000;
        let dt = time::OffsetDateTime::from_unix_timestamp_nanos(nanos)
            .expect("PolicyClock is bounded to valid UTC timestamps");
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
            dt.year(),
            u8::from(dt.month()),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.microsecond(),
        )
    }

    /// Convert to `chrono::DateTime<chrono::Utc>`.
    #[cfg(feature = "chrono")]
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
    #[cfg(feature = "chrono")]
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

/// Read the task-local scoped [`PolicyClock`] active inside
/// [`with_scoped_policy_clock`] or [`PinnedClockNode`], if any.
pub(crate) fn scoped_policy_clock() -> Option<PolicyClock> {
    SCOPED_POLICY_CLOCK.with(std::cell::Cell::get)
}

/// Read the active [`PolicyClock`] from a pinned-clock resolution scope (if
/// inside [`PinnedClockNode`] / [`with_scoped_policy_clock`]) or from the
/// GraphQL request context (`Request::data(clock)`).
///
/// On non-clock-bound `gomp1` authorized pages, clock suppression applies to
/// [`PolicyAuthority`](crate::graphql::auth::PolicyAuthority) only and does not
/// hide a request-level `PolicyClock` from this function. Row policies that
/// require cursor-stable time across pages must read
/// [`PolicyAuthority::cursor_policy_clock`](crate::graphql::auth::PolicyAuthority::cursor_policy_clock)
/// instead.
pub fn policy_clock_from_context(ctx: &async_graphql::Context<'_>) -> Option<PolicyClock> {
    scoped_policy_clock().or_else(|| ctx.data_opt::<PolicyClock>().copied())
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

/// Truncate a `chrono::DateTime<chrono::Utc>` to whole microseconds so Rust
/// derived-scalar comparisons match SQLite, PostgreSQL, SQL Server, and
/// [`PolicyClock`] precision.
#[cfg(feature = "chrono")]
#[doc(hidden)]
#[inline]
pub fn __gom_truncate_chrono_utc_micros(
    value: chrono::DateTime<chrono::Utc>,
) -> chrono::DateTime<chrono::Utc> {
    use chrono::Timelike as _;
    let nanos = (value.nanosecond() / 1_000) * 1_000;
    value.with_nanosecond(nanos).unwrap_or(value)
}

/// Truncate a `time::OffsetDateTime` to whole microseconds so Rust
/// derived-scalar comparisons match SQLite, PostgreSQL, SQL Server, and
/// [`PolicyClock`] precision.
#[cfg(feature = "time")]
#[doc(hidden)]
#[inline]
pub fn __gom_truncate_offset_datetime_micros(value: time::OffsetDateTime) -> time::OffsetDateTime {
    let nanos = value.unix_timestamp_nanos();
    let truncated = nanos - nanos.rem_euclid(1_000);
    time::OffsetDateTime::from_unix_timestamp_nanos(truncated).unwrap_or(value)
}

fn parse_ascii_digits_u32(bytes: &[u8]) -> Option<u32> {
    let mut acc: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(acc)
}

/// Parse a `DateText` / ISO-8601 / RFC 3339 / PostgreSQL / `time` timestamp
/// string into a microsecond-precision UTC instant in years `0001..=9999`,
/// matching the exact grammar normalized by derived-scalar SQL across SQLite,
/// PostgreSQL, and SQL Server.
///
/// Accepted shapes (after trimming ASCII whitespace):
/// - Date-only `YYYY-MM-DD` (interpreted as midnight UTC).
/// - Timestamp `YYYY-MM-DD[T|t| ]HH:MM:SS[.<1..=9 digits>]` followed by:
///   - empty (offset-less, interpreted as UTC regardless of session timezone),
///   - `Z` / `z` or ` UTC` / ` utc`,
///   - optional single space plus `±HH`, `±HHMM`, `±HH:MM`, or `±HH:MM:00`
///     within `-14:00..=+14:00`.
///
/// Sub-microsecond fractional digits (digits 7–9) are truncated to whole
/// microseconds. Unparseable values and out-of-range dates return `None`
/// (evaluating as SQL `UNKNOWN`).
#[doc(hidden)]
pub fn __gom_parse_temporal_instant(text: &str) -> Option<PolicyClock> {
    let trimmed = text.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if !trimmed.is_ascii() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 10 {
        if bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let year = parse_ascii_digits_u32(&bytes[0..4])?;
        if !(1..=9999).contains(&year) {
            return None;
        }
        let month =
            time::Month::try_from(u8::try_from(parse_ascii_digits_u32(&bytes[5..7])?).ok()?)
                .ok()?;
        let day = u8::try_from(parse_ascii_digits_u32(&bytes[8..10])?).ok()?;
        let date = time::Date::from_calendar_date(year as i32, month, day).ok()?;
        let utc = date.midnight().assume_utc();
        return PolicyClock::from_parts(utc.unix_timestamp(), 0).ok();
    }
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = parse_ascii_digits_u32(&bytes[0..4])?;
    if !(1..=9999).contains(&year) {
        return None;
    }
    let month =
        time::Month::try_from(u8::try_from(parse_ascii_digits_u32(&bytes[5..7])?).ok()?).ok()?;
    let day = u8::try_from(parse_ascii_digits_u32(&bytes[8..10])?).ok()?;
    let hour = u8::try_from(parse_ascii_digits_u32(&bytes[11..13])?).ok()?;
    let minute = u8::try_from(parse_ascii_digits_u32(&bytes[14..16])?).ok()?;
    let second = u8::try_from(parse_ascii_digits_u32(&bytes[17..19])?).ok()?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let date = time::Date::from_calendar_date(year as i32, month, day).ok()?;

    let mut rest = &trimmed[19..];
    let micros: u32 = if let Some(after_dot) = rest.strip_prefix('.') {
        let flen = after_dot
            .as_bytes()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if flen == 0 || flen > 9 {
            return None;
        }
        let mut acc: u32 = 0;
        let frac_bytes = &after_dot.as_bytes()[..flen];
        for i in 0..6 {
            let digit = frac_bytes.get(i).map_or(0, |b| u32::from(b - b'0'));
            acc = acc * 10 + digit;
        }
        rest = &after_dot[flen..];
        acc
    } else {
        0
    };

    let offset_secs: i32 =
        if rest.is_empty() || rest.eq_ignore_ascii_case("z") || rest.eq_ignore_ascii_case(" utc") {
            0
        } else {
            let tz = rest.strip_prefix(' ').unwrap_or(rest);
            let tz_bytes = tz.as_bytes();
            let sign: i32 = match *tz_bytes.first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let digits = &tz_bytes[1..];
            let (oh, om) = match digits.len() {
                2 => (parse_ascii_digits_u32(digits)?, 0),
                4 => (
                    parse_ascii_digits_u32(&digits[0..2])?,
                    parse_ascii_digits_u32(&digits[2..4])?,
                ),
                5 if digits[2] == b':' => (
                    parse_ascii_digits_u32(&digits[0..2])?,
                    parse_ascii_digits_u32(&digits[3..5])?,
                ),
                8 if digits[2] == b':' && &digits[5..8] == b":00" => (
                    parse_ascii_digits_u32(&digits[0..2])?,
                    parse_ascii_digits_u32(&digits[3..5])?,
                ),
                _ => return None,
            };
            if om > 59 || oh > 14 || (oh == 14 && om != 0) {
                return None;
            }
            sign * ((oh as i32) * 3600 + (om as i32) * 60)
        };

    let tod = time::Time::from_hms_micro(hour, minute, second, micros).ok()?;
    let utc = time::PrimitiveDateTime::new(date, tod)
        .assume_utc()
        .checked_sub(time::Duration::seconds(i64::from(offset_secs)))?;
    if !(1..=9999).contains(&utc.year()) {
        return None;
    }
    PolicyClock::from_parts(utc.unix_timestamp(), utc.microsecond()).ok()
}

/// Build a dialect-portable pure-scalar SQL expression that normalizes a
/// `DateText` column (`col_sql`) into a comparable UTC instant at microsecond
/// precision (`YYYY-MM-DDTHH:MM:SS.ffffffZ` on SQLite, `timestamptz` on
/// PostgreSQL, `DATETIMEOFFSET(6)` on SQL Server), yielding `NULL` for
/// unparseable text instead of raising a cast error.
#[doc(hidden)]
pub fn __gom_sql_temporal_text_expr(backend: DatabaseBackend, col_sql: &str) -> String {
    match backend {
        DatabaseBackend::Sqlite => {
            let s = format!("trim({col_sql}, char(9, 10, 13, 32))");
            let tz_raw =
                format!("ltrim(substr({s}, 20 + (substr({s}, 20, 1) = '.')), '0123456789')");
            let t = format!("ltrim({tz_raw}, ' ')");
            let tz_norm = format!(
                "(CASE \
                 WHEN {tz_raw} = '' OR upper({tz_raw}) = 'Z' OR upper({tz_raw}) = ' UTC' THEN '+00:00' \
                 WHEN {tz_raw} GLOB '  *' THEN NULL \
                 WHEN {t} GLOB '[+-][01][0-9]:[0-5][0-9]' AND substr({t}, 2, 5) <= '14:00' THEN {t} \
                 WHEN {t} GLOB '[+-][01][0-9][0-5][0-9]' AND substr({t}, 2, 4) <= '1400' THEN substr({t}, 1, 3) || ':' || substr({t}, 4, 2) \
                 WHEN {t} GLOB '[+-][01][0-9]' AND substr({t}, 2, 2) <= '14' THEN {t} || ':00' \
                 WHEN {t} GLOB '[+-][01][0-9]:[0-5][0-9]:00' AND substr({t}, 2, 5) <= '14:00' THEN substr({t}, 1, 6) \
                 END)"
            );
            let flen =
                format!("(length(substr({s}, 21)) - length(ltrim(substr({s}, 21), '0123456789')))");
            let frac6 = format!(
                "(CASE WHEN substr({s}, 20, 1) = '.' THEN substr(substr({s}, 21, {flen}) || '000000', 1, 6) ELSE '000000' END)"
            );
            let utc_sec = format!(
                "strftime('%Y-%m-%dT%H:%M:%S', substr({s}, 1, 10) || 'T' || substr({s}, 12, 8) || {tz_norm})"
            );
            format!(
                "((CASE \
                 WHEN {s} GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]' \
                   AND substr({s}, 1, 4) <> '0000' AND strftime('%Y-%m-%d', {s}) = {s} \
                   THEN {s} || 'T00:00:00.000000Z' \
                 WHEN substr({s}, 1, 19) GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9][Tt ][0-9][0-9]:[0-9][0-9]:[0-9][0-9]' \
                   AND substr({s}, 1, 4) <> '0000' AND strftime('%Y-%m-%d', substr({s}, 1, 10)) = substr({s}, 1, 10) \
                   AND substr({s}, 12, 2) <= '23' AND substr({s}, 15, 2) <= '59' AND substr({s}, 18, 2) <= '59' \
                   AND substr({s}, 20, 1) NOT GLOB '[0-9]' \
                   AND (substr({s}, 20, 1) <> '.' OR ({flen} BETWEEN 1 AND 9)) \
                   AND length({utc_sec}) = 19 AND substr({utc_sec}, 1, 4) BETWEEN '0001' AND '9999' \
                   THEN {utc_sec} || '.' || {frac6} || 'Z' \
                 END) COLLATE BINARY)"
            )
        }
        DatabaseBackend::Postgres => {
            let s = format!(
                "pg_catalog.btrim(({col_sql})::pg_catalog.text, pg_catalog.chr(9) || pg_catalog.chr(10) || pg_catalog.chr(13) || ' ')"
            );
            let valid_date = format!(
                "(pg_catalog.substr({s}, 1, 4) <> '0000' AND (\
                 pg_catalog.substr({s}, 6, 2) IN ('01','03','05','07','08','10','12') \
                 OR (pg_catalog.substr({s}, 6, 2) IN ('04','06','09','11') AND pg_catalog.substr({s}, 9, 2) <= '30') \
                 OR (pg_catalog.substr({s}, 6, 2) = '02' AND (pg_catalog.substr({s}, 9, 2) <= '28' \
                   OR (pg_catalog.substr({s}, 9, 2) = '29' AND (\
                     (CAST(pg_catalog.substr({s}, 1, 4) AS INTEGER) % 4 = 0 AND CAST(pg_catalog.substr({s}, 1, 4) AS INTEGER) % 100 <> 0) \
                     OR CAST(pg_catalog.substr({s}, 1, 4) AS INTEGER) % 400 = 0))))))"
            );
            let trunc6 =
                format!("pg_catalog.regexp_replace({s}, '^(.{{19}}\\.[0-9]{{6}})[0-9]+', '\\1')");
            let offset_cleaned = format!("pg_catalog.regexp_replace({trunc6}, ' ([+-])', '\\1')");
            format!(
                "(CASE \
                 WHEN {s} ~ '^[0-9]{{4}}-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])$' AND {valid_date} \
                   THEN ({s} || 'T00:00:00.000000+00:00')::pg_catalog.timestamptz \
                 WHEN {s} ~ '^[0-9]{{4}}-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])[Tt ]([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](\\.[0-9]{{1,9}}){{0,1}}(|[Zz]| [Uu][Tt][Cc]| {{0,1}}[+-](0[0-9]|1[0-3])(:[0-5][0-9](:00){{0,1}}|[0-5][0-9]){{0,1}}| {{0,1}}[+-]14(:00(:00){{0,1}}|00){{0,1}})$' AND {valid_date} \
                   THEN (CASE \
                     WHEN {s} ~ '^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}[Tt ][0-9]{{2}}:[0-9]{{2}}:[0-9]{{2}}(\\.[0-9]{{1,9}}){{0,1}}$' \
                       THEN ({trunc6} || '+00:00')::pg_catalog.timestamptz \
                     WHEN ({offset_cleaned})::pg_catalog.timestamptz BETWEEN '0001-01-01T00:00:00.000000+00:00'::pg_catalog.timestamptz AND '9999-12-31T23:59:59.999999+00:00'::pg_catalog.timestamptz \
                       THEN ({offset_cleaned})::pg_catalog.timestamptz \
                     ELSE NULL \
                   END) \
                 ELSE NULL \
                 END)"
            )
        }
        DatabaseBackend::Mssql => {
            let s = format!(
                "TRIM(CHAR(9) + CHAR(10) + CHAR(13) + N' ' FROM (CONVERT(nvarchar(max), {col_sql}) COLLATE Latin1_General_100_BIN2))"
            );
            let flen = format!(
                "(PATINDEX(N'%[^0-9]%', (SUBSTRING({s}, 21, LEN({s})) + N'!') COLLATE Latin1_General_100_BIN2) - 1)"
            );
            let frac6 = format!(
                "(CASE WHEN SUBSTRING({s}, 20, 1) COLLATE Latin1_General_100_BIN2 = N'.' THEN \
                 (CASE WHEN {flen} BETWEEN 1 AND 9 THEN LEFT(SUBSTRING({s}, 21, {flen}) + N'000000', 6) END) \
                 ELSE N'000000' END)"
            );
            let tz = format!(
                "SUBSTRING({s}, 20 + CASE WHEN SUBSTRING({s}, 20, 1) COLLATE Latin1_General_100_BIN2 = N'.' THEN PATINDEX(N'%[^0-9]%', (SUBSTRING({s}, 21, LEN({s})) + N'!') COLLATE Latin1_General_100_BIN2) ELSE 0 END, LEN({s}))"
            );
            let tz_norm = format!(
                "(CASE \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 = N'' OR UPPER({tz} COLLATE Latin1_General_100_BIN2) COLLATE Latin1_General_100_BIN2 = N'Z' OR UPPER({tz} COLLATE Latin1_General_100_BIN2) COLLATE Latin1_General_100_BIN2 = N' UTC' THEN N'+00:00' \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N'[+-][0-9][0-9]:[0-9][0-9]' THEN {tz} \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N' [+-][0-9][0-9]:[0-9][0-9]' THEN SUBSTRING({tz}, 2, 6) \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N'[+-][0-9][0-9][0-9][0-9]' THEN LEFT({tz}, 3) + N':' + RIGHT({tz}, 2) \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N' [+-][0-9][0-9][0-9][0-9]' THEN SUBSTRING({tz}, 2, 3) + N':' + RIGHT({tz}, 2) \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N'[+-][0-9][0-9]' THEN {tz} + N':00' \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N' [+-][0-9][0-9]' THEN SUBSTRING({tz}, 2, 3) + N':00' \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N'[+-][0-9][0-9]:[0-9][0-9]:00' THEN LEFT({tz}, 6) \
                 WHEN {tz} COLLATE Latin1_General_100_BIN2 LIKE N' [+-][0-9][0-9]:[0-9][0-9]:00' THEN SUBSTRING({tz}, 2, 6) \
                 END)"
            );
            format!(
                "(CASE \
                 WHEN LEN({s}) = 10 AND {s} COLLATE Latin1_General_100_BIN2 LIKE N'[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]' \
                   THEN TRY_CAST({s} + N'T00:00:00.000000+00:00' AS DATETIMEOFFSET(6)) \
                 WHEN LEN({s}) >= 19 AND LEFT({s}, 19) COLLATE Latin1_General_100_BIN2 LIKE N'[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9][Tt ][0-9][0-9]:[0-9][0-9]:[0-9][0-9]' \
                   THEN TRY_CAST(LEFT({s}, 10) + N'T' + SUBSTRING({s}, 12, 8) + N'.' + {frac6} + {tz_norm} AS DATETIMEOFFSET(6)) \
                 ELSE NULL \
                 END)"
            )
        }
        DatabaseBackend::Mysql => col_sql.to_owned(),
    }
}

/// Build a dialect-portable pure-scalar SQL expression that normalizes a typed
/// temporal column (`chrono::DateTime<Utc>` or `time::OffsetDateTime`) to
/// microsecond precision on every backend.
#[doc(hidden)]
pub fn __gom_sql_temporal_typed_expr(backend: DatabaseBackend, col_sql: &str) -> String {
    match backend {
        DatabaseBackend::Sqlite => __gom_sql_temporal_text_expr(backend, col_sql),
        DatabaseBackend::Postgres => format!("({col_sql})::pg_catalog.timestamptz"),
        DatabaseBackend::Mssql => format!(
            "DATEADD(nanosecond, -(DATEPART(nanosecond, CAST({col_sql} AS DATETIMEOFFSET(7))) % 1000), CAST({col_sql} AS DATETIMEOFFSET(7)))"
        ),
        DatabaseBackend::Mysql => col_sql.to_owned(),
    }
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
        #[cfg(feature = "chrono")]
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
    fn parse_rfc3339_requires_t_or_space_separator() {
        let expected = PolicyClock::parse_rfc3339("2026-12-03T09:15:30.123456Z").unwrap();
        for valid in [
            "2026-12-03T09:15:30.123456Z",
            "2026-12-03t09:15:30.123456Z",
            "2026-12-03 09:15:30.123456Z",
            "  2026-12-03 09:15:30.123456Z  ",
        ] {
            assert_eq!(
                PolicyClock::parse_rfc3339(valid),
                Ok(expected),
                "expected valid RFC 3339 timestamp to parse: {valid}"
            );
        }
        for invalid in [
            "2026-12-03_09:15:30Z",
            "2026-12-03X09:15:30Z",
            "2026-12-03/09:15:30Z",
            "2026-12-03-09:15:30Z",
            "2026-12-03\t09:15:30Z",
        ] {
            assert_eq!(
                PolicyClock::parse_rfc3339(invalid),
                Err(PolicyClockError::InvalidFormat),
                "expected non-T/t/space separator to fail: {invalid}"
            );
        }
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
        let expected = PolicyClock::parse_rfc3339("2026-01-01T00:00:00Z").unwrap();
        for text in [
            "2026-01-01",
            "  2026-01-01  ",
            "2026-01-01T00:00:00Z",
            "2026-01-01t00:00:00z",
            "2026-01-01T00:00:00.000000Z",
            "2026-01-01T01:00:00+01:00",
            "2026-01-01T01:00:00+0100",
            "2026-01-01T01:00:00+01",
            "2025-12-31T19:00:00-05:00",
            "2025-12-31T19:00:00-0500",
            "2025-12-31T19:00:00-05",
            "2026-01-01 00:00:00+00",
            "2026-01-01 00:00:00 +00:00:00",
            "2026-01-01 00:00:00 UTC",
            "2026-01-01 00:00:00",
            "2026-01-01T00:00:00",
        ] {
            assert_eq!(
                __gom_parse_temporal_instant(text),
                Some(expected),
                "failed to normalize {text}"
            );
        }

        // Sub-microsecond digits truncate rather than round.
        let expected_us = PolicyClock::parse_rfc3339("2023-11-14T22:15:00.000450Z").unwrap();
        assert_eq!(
            __gom_parse_temporal_instant("2023-11-14T22:15:00.000450999Z"),
            Some(expected_us)
        );
        assert_eq!(
            __gom_parse_temporal_instant("2023-11-14 23:15:00.0004509+0100"),
            Some(expected_us)
        );
        // Valid leap day accepted; non-leap Feb 29 and Feb 30 rejected.
        assert!(__gom_parse_temporal_instant("2024-02-29").is_some());
        for invalid in [
            "",
            "not-a-timestamp",
            "2023-02-29",
            "2023-02-30",
            "2023-04-31",
            "0000-01-01",
            "2023-11-14T25:00:00Z",
            "2023-11-14T22:15:00+14:01",
            "2023-11-14T22:15:00+25:00",
            "2023-11-14T22:15:00.Z",
            "2023-11-14T22:15:00.1234567890Z",
            "2023-11-14T22:15:00  +00:00",
            "0001-01-01T00:00:00+05:00",
            "9999-12-31T23:59:59-05:00",
        ] {
            assert_eq!(
                __gom_parse_temporal_instant(invalid),
                None,
                "expected invalid temporal text to yield None: {invalid}"
            );
        }

        #[cfg(feature = "chrono")]
        {
            let with_nanos = chrono::DateTime::from_timestamp(1_700_000_100, 450_999).unwrap();
            assert_eq!(
                __gom_truncate_chrono_utc_micros(with_nanos),
                chrono::DateTime::from_timestamp(1_700_000_100, 450_000).unwrap()
            );
        }
    }
}
