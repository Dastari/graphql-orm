//! Internal time types and the compatibility rules for existing temporal text.

use time::format_description::well_known::Rfc3339;
#[cfg(all(feature = "postgres", feature = "time"))]
use time::macros::format_description;
use time::{Date, Duration, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

#[cfg(all(feature = "postgres", feature = "time"))]
const DATE: &[time::format_description::FormatItem<'_>] =
    format_description!("[year]-[month]-[day]");
// The Gregorian calendar repeats every 400 years. Validate and normalize
// calendar dates in a cycle that time can represent without enabling
// large-dates for consumers.
const DAYS_PER_CYCLE: i64 = 146_097;
const CYCLE_START_YEAR: i32 = 2000;
const CYCLE_START_JULIAN_DAY: i32 = time::macros::date!(2000 - 01 - 01).to_julian_day();
const UNIX_JULIAN_DAY: i32 = time::macros::date!(1970 - 01 - 01).to_julian_day();
const SECONDS_PER_DAY: i64 = 86_400;
const NANOS_PER_SECOND: i128 = 1_000_000_000;

pub(crate) fn legacy_year(year: i32) -> bool {
    (-262_143..=262_142).contains(&year)
}

/// Proleptic Gregorian date used as the UTC calendar anchor for filters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CalendarDate(i32);

impl CalendarDate {
    /// Construct a calendar date with a one-based month and day.
    ///
    /// Returns `None` for invalid dates and years outside the supported range
    /// of −262143 through +262142.
    pub fn from_ymd_opt(year: i32, month: u32, day: u32) -> Option<Self> {
        if !legacy_year(year) {
            return None;
        }
        let month = Month::try_from(u8::try_from(month).ok()?).ok()?;
        let day = u8::try_from(day).ok()?;
        let relative_year = year - CYCLE_START_YEAR;
        let cycle = relative_year.div_euclid(400);
        let cycle_year = CYCLE_START_YEAR + relative_year.rem_euclid(400);
        let date = Date::from_calendar_date(cycle_year, month, day).ok()?;
        let days =
            i64::from(date.to_julian_day() - UNIX_JULIAN_DAY) + i64::from(cycle) * DAYS_PER_CYCLE;
        Some(Self(i32::try_from(days).ok()?))
    }

    /// Return the year, one-based month, and one-based day.
    pub fn to_ymd(self) -> (i32, u32, u32) {
        let julian_day = i64::from(self.0) + i64::from(UNIX_JULIAN_DAY);
        let relative_day = julian_day - i64::from(CYCLE_START_JULIAN_DAY);
        let cycle = relative_day.div_euclid(DAYS_PER_CYCLE);
        let cycle_day = relative_day.rem_euclid(DAYS_PER_CYCLE) as i32;
        let (year, month, day) = Date::from_julian_day(CYCLE_START_JULIAN_DAY + cycle_day)
            .expect("normalized day within the Gregorian cycle")
            .to_calendar_date();
        (
            year + cycle as i32 * 400,
            u32::from(u8::from(month)),
            u32::from(day),
        )
    }

    /// Return today's date in UTC.
    pub fn today_utc() -> Self {
        Self::from_time(OffsetDateTime::now_utc().date())
    }

    pub(crate) fn from_time(date: Date) -> Self {
        Self(date.to_julian_day() - UNIX_JULIAN_DAY)
    }

    #[cfg(any(feature = "_mssql", all(feature = "postgres", feature = "time")))]
    pub(crate) fn to_time(self) -> Option<Date> {
        Date::from_julian_day(self.0 + UNIX_JULIAN_DAY).ok()
    }

    fn from_unix_days(days: i64) -> Option<Self> {
        let date = Self(i32::try_from(days).ok()?);
        legacy_year(date.to_ymd().0).then_some(date)
    }

    #[cfg(feature = "_mssql")]
    pub(crate) fn from_tds_days(days: u32) -> Option<Self> {
        const TDS_EPOCH: i32 =
            time::macros::date!(0001 - 01 - 01).to_julian_day() - UNIX_JULIAN_DAY;
        Self::from_unix_days(i64::from(TDS_EPOCH) + i64::from(days))
    }

    #[cfg(any(feature = "sqlite", feature = "spatial"))]
    pub(crate) fn midnight_at(self, days: i32) -> Option<(i64, u32)> {
        let date = Self::from_unix_days(i64::from(self.0) + i64::from(days))?;
        Some((i64::from(date.0) * SECONDS_PER_DAY, 0))
    }

    pub(crate) fn with_time(self, clock: Time) -> CivilDateTime {
        CivilDateTime { date: self, clock }
    }
}

impl std::fmt::Display for CalendarDate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (year, month, day) = self.to_ymd();
        if (0..=9999).contains(&year) {
            write!(formatter, "{year:04}-{month:02}-{day:02}")
        } else {
            write!(formatter, "{year:+05}-{month:02}-{day:02}")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CivilDateTime {
    pub(crate) date: CalendarDate,
    pub(crate) clock: Time,
}

impl CivilDateTime {
    pub(crate) fn from_time(stamp: PrimitiveDateTime) -> Self {
        CalendarDate::from_time(stamp.date()).with_time(stamp.time())
    }

    #[cfg(any(feature = "_mssql", all(feature = "postgres", feature = "time")))]
    pub(crate) fn to_time(self) -> Option<PrimitiveDateTime> {
        Some(self.date.to_time()?.with_time(self.clock))
    }

    fn unix_seconds(self) -> i64 {
        let (hour, minute, second) = self.clock.as_hms();
        i64::from(self.date.0) * SECONDS_PER_DAY
            + i64::from(hour) * 3600
            + i64::from(minute) * 60
            + i64::from(second)
    }

    fn unix_nanos(self) -> i128 {
        i128::from(self.unix_seconds()) * NANOS_PER_SECOND + i128::from(self.clock.nanosecond())
    }

    fn from_unix_nanos(nanos: i128) -> Option<Self> {
        let seconds = i64::try_from(nanos.div_euclid(NANOS_PER_SECOND)).ok()?;
        let date = CalendarDate::from_unix_days(seconds.div_euclid(SECONDS_PER_DAY))?;
        let second_of_day = seconds.rem_euclid(SECONDS_PER_DAY);
        let clock = Time::from_hms_nano(
            (second_of_day / 3600) as u8,
            (second_of_day / 60 % 60) as u8,
            (second_of_day % 60) as u8,
            nanos.rem_euclid(NANOS_PER_SECOND) as u32,
        )
        .expect("normalized time within the day");
        Some(date.with_time(clock))
    }

    pub(crate) fn checked_add(self, duration: Duration) -> Option<Self> {
        Self::from_unix_nanos(
            self.unix_nanos()
                .checked_add(duration.whole_nanoseconds())?,
        )
    }
}

/// Internal SQLx codec for stored runtime and backup timestamps.
#[cfg(feature = "postgres")]
#[derive(Clone, Copy)]
pub(crate) struct PgTimestamp(pub(crate) Timestamp);

#[cfg(feature = "postgres")]
impl PgTimestamp {
    const EPOCH_NANOS: i128 = 946_684_800 * NANOS_PER_SECOND;

    pub(crate) fn decode_binary(micros: i64) -> Option<Timestamp> {
        if matches!(micros, i64::MIN | i64::MAX) {
            return None; // PostgreSQL infinities.
        }
        CivilDateTime::from_unix_nanos(Self::EPOCH_NANOS + i128::from(micros) * 1_000)
            .map(Timestamp::from_utc)
    }
}

#[cfg(feature = "postgres")]
impl sqlx::Type<sqlx::Postgres> for PgTimestamp {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        // PostgreSQL's built-in TIMESTAMPTZ OID.
        sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(1184))
    }
}

#[cfg(feature = "postgres")]
impl sqlx::Encode<'_, sqlx::Postgres> for PgTimestamp {
    fn encode_by_ref(
        &self,
        buffer: &mut sqlx::postgres::PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        // Represent leap seconds as the following ordinary second on PostgreSQL's wire.
        let leap = i128::from(self.0.leap_second) * NANOS_PER_SECOND;
        let micros = (self.0.utc.unix_nanos() - Self::EPOCH_NANOS + leap) / 1_000;
        sqlx::Encode::<sqlx::Postgres>::encode(i64::try_from(micros)?, buffer)
    }

    fn size_hint(&self) -> usize {
        size_of::<i64>()
    }
}

#[cfg(feature = "postgres")]
impl sqlx::Decode<'_, sqlx::Postgres> for PgTimestamp {
    fn decode(value: sqlx::postgres::PgValueRef<'_>) -> Result<Self, sqlx::error::BoxDynError> {
        use sqlx::postgres::PgValueFormat;
        match value.format() {
            PgValueFormat::Binary => {
                let bytes: [u8; 8] = value.as_bytes()?.try_into()?;
                Self::decode_binary(i64::from_be_bytes(bytes))
            }
            PgValueFormat::Text => parse_postgres_iso(value.as_str()?),
        }
        .map(Self)
        .ok_or_else(|| Box::new(TemporalParseError) as sqlx::error::BoxDynError)
    }
}

/// Decode ISO DateStyle output, which SQLx requests at connection startup.
#[cfg(all(feature = "postgres", feature = "time"))]
pub(crate) fn postgres_text_timestamp(text: &str) -> Option<OffsetDateTime> {
    let (text, is_bc) = match text.strip_suffix(" BC") {
        Some(adjusted) => (adjusted, true),
        None => (text, false),
    };
    let (date, clock_with_offset) = text.split_once(' ')?;
    let (clock, offset) = clock_with_offset.split_at(clock_with_offset.find(['+', '-'])?);
    let clock = Time::parse(
        clock,
        format_description!("[hour]:[minute]:[second][optional [.[subsecond]]]"),
    )
    .ok()?;
    let offset = UtcOffset::parse(
        offset,
        format_description!(
            "[offset_hour sign:mandatory][optional [:[offset_minute]]][optional [:[offset_second]]]"
        ),
    )
    .ok()?;
    let utc_shift = Duration::seconds(-i64::from(offset.whole_seconds()));

    // The session-local date can lie just outside the UTC wire range.
    let utc = match (is_bc, date) {
        (true, "0001-12-31") => Date::parse("0000-12-31", DATE)
            .ok()?
            .with_time(clock)
            .checked_add(utc_shift),
        (true, _) => None,
        (false, "10000-01-01") => Date::parse("9999-12-31", DATE)
            .ok()?
            .with_time(clock)
            .checked_add(Duration::DAY + utc_shift),
        (false, _) => Date::parse(date, DATE)
            .ok()?
            .with_time(clock)
            .checked_add(utc_shift),
    }?;
    Some(utc.assume_utc())
}

/// An instant with its explicit offset and any legacy leap-second flag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Timestamp {
    pub(crate) utc: CivilDateTime,
    pub(crate) offset: UtcOffset,
    pub(crate) leap_second: bool,
}

impl Timestamp {
    pub(crate) fn from_utc(utc: CivilDateTime) -> Self {
        Self {
            utc,
            offset: UtcOffset::UTC,
            leap_second: false,
        }
    }

    #[cfg(feature = "time")]
    pub(crate) fn from_offset_datetime(value: OffsetDateTime) -> Option<Self> {
        let offset = value.offset();
        if offset.whole_seconds().abs() >= 86_400 {
            return None;
        }
        let utc = CivilDateTime::from_unix_nanos(value.unix_timestamp_nanos())?;
        Some(Self {
            utc,
            offset,
            leap_second: false,
        })
    }

    #[cfg(feature = "chrono")]
    pub(crate) fn from_chrono(value: chrono::DateTime<chrono::FixedOffset>) -> Self {
        let (utc, leap_second) = chrono_naive(value.naive_utc());
        let offset = UtcOffset::from_whole_seconds(value.offset().local_minus_utc())
            .expect("chrono offsets fit in time");
        Self {
            utc,
            offset,
            leap_second,
        }
    }

    pub(crate) fn from_local(
        local: CivilDateTime,
        offset: UtcOffset,
        leap_second: bool,
    ) -> Option<Self> {
        let utc = local.checked_add(Duration::seconds(-i64::from(offset.whole_seconds())))?;
        Some(Self {
            utc,
            offset,
            leap_second,
        })
    }

    pub(crate) fn subsec_nanos(self) -> u32 {
        self.utc.clock.nanosecond() + if self.leap_second { 1_000_000_000 } else { 0 }
    }

    pub(crate) fn ordering_key(self) -> (i64, u32) {
        (self.utc.unix_seconds(), self.subsec_nanos())
    }

    pub(crate) fn canonical_utc(self) -> String {
        let rounded = self
            .utc
            .checked_add(Duration::nanoseconds(500))
            .unwrap_or(self.utc);
        let leap = self.leap_second && rounded.clock.second() == self.utc.clock.second();
        let seconds = rounded.clock.second() + u8::from(leap);
        format!(
            "{}T{:02}:{:02}:{seconds:02}.{:06}Z",
            rounded.date,
            rounded.clock.hour(),
            rounded.clock.minute(),
            rounded.clock.microsecond(),
        )
    }
}

#[derive(Debug)]
pub(crate) struct TemporalParseError;

impl std::fmt::Display for TemporalParseError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("invalid date or timestamp")
    }
}

impl std::error::Error for TemporalParseError {}

pub(crate) fn parse_rfc3339(text: &str) -> Result<Timestamp, TemporalParseError> {
    if !matches!(text.as_bytes().get(10), Some(b'T' | b't' | b' ')) {
        return Err(TemporalParseError);
    }
    let leap_second = text.as_bytes().get(17..19) == Some(b"60");
    let unicode_minus = text
        .get(19..)
        .ok_or(TemporalParseError)?
        .find('−')
        .map(|i| 19 + i);
    let mut normalized;
    let text = if leap_second || unicode_minus.is_some() {
        normalized = text.to_owned();
        if let Some(index) = unicode_minus {
            normalized.replace_range(index..index + '−'.len_utf8(), "-");
        }
        // Parse the preceding second so the time parser does not replace the
        // leap second and its original fraction with .999999999.
        if leap_second {
            normalized.replace_range(17..19, "59");
        }
        normalized.as_str()
    } else {
        text
    };
    let value = OffsetDateTime::parse(text, &Rfc3339).map_err(|_| TemporalParseError)?;
    let offset = value.offset();
    if offset.whole_seconds().abs() >= 86_400 {
        return Err(TemporalParseError);
    }
    Timestamp::from_local(
        CivilDateTime::from_time(value.date().with_time(value.time())),
        offset,
        leap_second,
    )
    .ok_or(TemporalParseError)
}

// The old stored and typed-text parsers also allow signed years, unpadded
// components and optional whitespace. Parse the spelling here and pass
// calendar validation and arithmetic to time.
fn digits(text: &mut &str, width: usize) -> Option<i32> {
    let count = text
        .bytes()
        .take(width)
        .take_while(u8::is_ascii_digit)
        .count();
    let (value, rest) = text.split_at(count);
    *text = rest;
    value.parse().ok()
}

fn number(text: &mut &str, width: usize) -> Option<i32> {
    *text = text.trim_start();
    digits(text, width)
}

fn date_prefix(text: &mut &str, relaxed: bool) -> Option<CalendarDate> {
    *text = text.trim_start();
    let year = match text.as_bytes().first()? {
        b'+' => {
            *text = &text[1..];
            digits(text, usize::MAX)?
        }
        b'-' => {
            *text = &text[1..];
            -digits(text, usize::MAX)?
        }
        _ => digits(text, 4)?,
    };
    let delimiter = |text: &mut &str| {
        if relaxed {
            *text = text.trim_start();
        }
        *text = text.strip_prefix('-')?;
        Some(())
    };
    delimiter(text)?;
    let month = number(text, 2)? as u32;
    delimiter(text)?;
    let day = number(text, 2)? as u32;
    CalendarDate::from_ymd_opt(year, month, day)
}

fn clock_prefix(text: &mut &str, relaxed: bool) -> Option<(Time, bool)> {
    let hour = number(text, 2)? as u8;
    if relaxed {
        *text = text.trim_start();
    }
    *text = text.strip_prefix(':')?;
    let minute = number(text, 2)? as u8;
    if relaxed {
        *text = text.trim_start();
    }
    *text = text.strip_prefix(':')?;
    let second = number(text, 2)? as u8;
    let leap_second = second == 60;
    let mut nanos = 0;
    if let Some(fraction) = text.strip_prefix('.') {
        let width = fraction.bytes().take_while(u8::is_ascii_digit).count();
        let precision = width.min(9);
        nanos = fraction[..precision].parse::<u32>().ok()? * 10u32.pow((9 - precision) as u32);
        *text = &fraction[width..];
    }
    let time = Time::from_hms_nano(hour, minute, second - u8::from(leap_second), nanos).ok()?;
    Some((time, leap_second))
}

#[cfg(feature = "_mssql")]
pub(crate) fn parse_clock(mut text: &str) -> Option<Time> {
    let (clock, leap_second) = clock_prefix(&mut text, true)?;
    (text.is_empty() && !leap_second).then_some(clock)
}

fn offset_prefix(text: &mut &str, allow_missing_minutes: bool) -> Option<UtcOffset> {
    if let Some(rest) = text.strip_prefix(['Z', 'z']) {
        *text = rest;
        return Some(UtcOffset::UTC);
    }
    let minus = text.starts_with(['-', '−']);
    let sign = text.chars().next()?;
    if !matches!(sign, '+' | '-' | '−') {
        return None;
    }
    *text = &text[sign.len_utf8()..];
    let hour = exact_two_digits(text)?;
    *text = text.trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let minute = if allow_missing_minutes && text.is_empty() {
        0
    } else {
        exact_two_digits(text)?
    };
    if hour >= 24 || minute >= 60 {
        return None;
    }
    let seconds = hour * 3600 + minute * 60;
    UtcOffset::from_whole_seconds(if minus { -seconds } else { seconds }).ok()
}

fn exact_two_digits(text: &mut &str) -> Option<i32> {
    let len = text.len();
    let value = digits(text, 2)?;
    (len - text.len() == 2).then_some(value)
}

pub(crate) fn parse_relaxed_timestamp(text: &str) -> Result<Timestamp, TemporalParseError> {
    fn parse(mut text: &str) -> Option<Timestamp> {
        let date = date_prefix(&mut text, true)?;
        text = text.strip_prefix(['T', 't', ' '])?;
        let (clock, leap_second) = clock_prefix(&mut text, true)?;
        text = text.trim_start();
        let offset = if text.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("UTC")) {
            text = &text[3..];
            UtcOffset::UTC
        } else {
            offset_prefix(&mut text, false)?
        };
        text.trim_start().is_empty().then_some(())?;
        Timestamp::from_local(date.with_time(clock), offset, leap_second)
    }

    parse_rfc3339(text).or_else(|_| parse(text).ok_or(TemporalParseError))
}

pub(crate) fn parse_legacy_date(mut text: &str, relaxed: bool) -> Option<CalendarDate> {
    let date = date_prefix(&mut text, relaxed)?;
    text.is_empty().then_some(date)
}

pub(crate) fn parse_naive(
    mut text: &str,
    separator: char,
    relaxed: bool,
) -> Option<(CivilDateTime, bool)> {
    let date = date_prefix(&mut text, relaxed)?;
    if relaxed || separator == ' ' {
        text = text.trim_start();
    }
    if separator != ' ' {
        text = text.strip_prefix(separator)?;
    }
    let (clock, leap_second) = clock_prefix(&mut text, relaxed)?;
    if relaxed {
        text = text.trim_start();
    }
    text.is_empty()
        .then_some((date.with_time(clock), leap_second))
}

#[cfg(feature = "postgres")]
pub(crate) fn parse_postgres_iso(mut text: &str) -> Option<Timestamp> {
    let date = date_prefix(&mut text, false)?;
    let (clock, leap_second) = clock_prefix(&mut text, false)?;
    text = text.trim_start();
    let offset = offset_prefix(&mut text, true)?;
    text.is_empty().then_some(())?;
    Timestamp::from_local(date.with_time(clock), offset, leap_second)
}

/// Parse a calendar operand and record whether it includes an explicit offset.
pub(crate) fn parse_calendar(text: &str) -> Option<(Timestamp, bool)> {
    if let Ok(value) = parse_rfc3339(text) {
        return Some((value, true));
    }
    for separator in ['T', ' '] {
        if let Some((value, leap_second)) = parse_naive(text, separator, false) {
            return Some((
                Timestamp {
                    leap_second,
                    ..Timestamp::from_utc(value)
                },
                false,
            ));
        }
    }
    let date = parse_legacy_date(text, false)?;
    Some((Timestamp::from_utc(date.with_time(Time::MIDNIGHT)), false))
}

#[cfg(feature = "chrono")]
pub(crate) fn chrono_naive(value: chrono::NaiveDateTime) -> (CivilDateTime, bool) {
    use chrono::Timelike;
    let date = chrono_date(value.date());
    let clock = Time::from_hms_nano(
        value.hour() as u8,
        value.minute() as u8,
        value.second() as u8,
        value.nanosecond() % 1_000_000_000,
    )
    .expect("chrono clocks fit in time");
    (date.with_time(clock), value.nanosecond() >= 1_000_000_000)
}

#[cfg(feature = "chrono")]
pub(crate) fn chrono_date(value: chrono::NaiveDate) -> CalendarDate {
    use chrono::Datelike;

    CalendarDate::from_ymd_opt(value.year(), value.month(), value.day())
        .expect("chrono dates fit the legacy range")
}

#[cfg(feature = "time")]
pub(crate) fn time_datetime_text(value: PrimitiveDateTime) -> String {
    format!(
        "{} {}",
        display_date(value.date()),
        clock_text(value.time())
    )
}

#[cfg(feature = "time")]
pub(crate) fn time_offset_text(value: OffsetDateTime) -> String {
    format!(
        "{} {}",
        time_datetime_text(value.date().with_time(value.time())),
        offset_text(value.offset())
    )
}

#[cfg(any(feature = "_mssql", feature = "time"))]
pub(crate) fn display_date(date: Date) -> String {
    CalendarDate::from_time(date).to_string()
}

#[cfg(any(feature = "_mssql", feature = "time"))]
pub(crate) fn clock_text(time: Time) -> String {
    let (hour, minute, second, nanos) = time.as_hms_nano();
    let mut text = format!("{hour:02}:{minute:02}:{second:02}");
    if nanos != 0 {
        use std::fmt::Write as _;
        if nanos.is_multiple_of(1_000_000) {
            write!(text, ".{:03}", time.millisecond()).unwrap();
        } else if nanos.is_multiple_of(1_000) {
            write!(text, ".{:06}", time.microsecond()).unwrap();
        } else {
            write!(text, ".{nanos:09}").unwrap();
        }
    }
    text
}

#[cfg(any(feature = "_mssql", feature = "time"))]
fn offset_text(offset: UtcOffset) -> String {
    let (hour, minute, second) = offset.as_hms();
    let sign = if offset.is_negative() { '-' } else { '+' };
    let mut text = format!(
        "{sign}{:02}:{:02}",
        hour.unsigned_abs(),
        minute.unsigned_abs()
    );
    if second != 0 {
        use std::fmt::Write as _;
        write!(text, ":{:02}", second.unsigned_abs()).unwrap();
    }
    text
}

#[cfg(feature = "_mssql")]
pub(crate) fn mssql_rfc3339(value: OffsetDateTime) -> String {
    mssql_rfc3339_parts(
        CivilDateTime::from_time(value.date().with_time(value.time())),
        value.offset(),
    )
}

#[cfg(feature = "_mssql")]
pub(crate) fn mssql_rfc3339_parts(value: CivilDateTime, offset: UtcOffset) -> String {
    // SQL Server stores offset minutes and uses the established UTC spelling.
    let zone = if offset.is_utc() {
        "Z".to_owned()
    } else {
        offset_text(offset)
    };
    format!("{}T{}{zone}", value.date, clock_text(value.clock))
}
