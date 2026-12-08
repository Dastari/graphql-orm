use std::sync::LazyLock;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::{TimeZone, TimeZoneDatabase};

use crate::AiError;
use crate::harness_text::is_control_or_format;

use super::constants::MAX_AI_USAGE_TIMEZONE_BYTES;
use super::types::AiUsageTimeBucket;

static BUNDLED_TZDB: LazyLock<TimeZoneDatabase> = LazyLock::new(TimeZoneDatabase::bundled);

pub(super) fn parse_iana_timezone(raw: &str) -> Result<(TimeZone, String), AiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed != raw
        || trimmed.len() > MAX_AI_USAGE_TIMEZONE_BYTES
        || trimmed.chars().any(is_control_or_format)
    {
        return Err(AiError::InvalidInput(
            "invalid AI usage rollup IANA timezone".to_owned(),
        ));
    }
    let tz = BUNDLED_TZDB.get(trimmed).map_err(|_| {
        AiError::InvalidInput("unknown or non-IANA AI usage rollup timezone".to_owned())
    })?;
    let name = tz
        .iana_name()
        .ok_or_else(|| {
            AiError::InvalidInput("unknown or non-IANA AI usage rollup timezone".to_owned())
        })?
        .to_owned();
    Ok((tz, name))
}

/// Computed local IANA time bucket bounds and display label.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ComputedTimeBucket {
    pub(crate) start: i64,
    pub(crate) end: i64,
    pub(crate) label: String,
}

/// Computes the exact local IANA timezone bucket (`[start, end)` in Unix
/// seconds and localized label) containing `timestamp`.
pub(crate) fn compute_time_bucket(
    timestamp: i64,
    granularity: AiUsageTimeBucket,
    tz: &TimeZone,
) -> Result<ComputedTimeBucket, AiError> {
    let ts = Timestamp::from_second(timestamp).map_err(|_| {
        AiError::InvalidConfiguration("stored usage timestamp out of range".to_owned())
    })?;
    let local = ts.to_zoned(tz.clone());

    match granularity {
        AiUsageTimeBucket::Hour => {
            let target_key = (local.date(), local.hour(), local.offset().seconds());
            let candidate_start = timestamp
                .saturating_sub(i64::from(local.minute()) * 60 + i64::from(local.second()));
            let start = match local_hour_key(candidate_start, tz) {
                Some(key) if key == target_key => candidate_start,
                _ => {
                    // Handles rare mid-hour DST transitions (for example
                    // Australia/Lord_Howe 30-minute spring-forward) via exact
                    // binary search in [candidate_start, timestamp].
                    let mut lo = candidate_start;
                    let mut hi = timestamp;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        if local_hour_key(mid, tz) == Some(target_key) {
                            hi = mid;
                        } else {
                            lo = mid + 1;
                        }
                    }
                    lo
                }
            };
            let start_local = Timestamp::from_second(start)
                .map_err(|_| {
                    AiError::InvalidConfiguration("computed hour bucket out of range".to_owned())
                })?
                .to_zoned(tz.clone());

            let standard_end = start
                .checked_add(3600)
                .ok_or_else(|| AiError::InvalidConfiguration("hour bucket overflow".to_owned()))?;
            let end = if local_hour_key(standard_end - 1, tz) == Some(target_key) {
                standard_end
            } else {
                let mut lo = start + 1;
                let mut hi = standard_end;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    if local_hour_key(mid, tz) == Some(target_key) {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                lo
            };

            Ok(ComputedTimeBucket {
                start,
                end,
                label: format_zoned_rfc3339(&start_local),
            })
        }
        AiUsageTimeBucket::Day => {
            let date = local.date();
            let start = local
                .start_of_day()
                .map_err(|_| {
                    AiError::InvalidConfiguration("cannot resolve local day start".to_owned())
                })?
                .timestamp()
                .as_second();
            let next_date = date.tomorrow().map_err(|_| {
                AiError::InvalidConfiguration("day bucket date overflow".to_owned())
            })?;
            let end = next_date
                .at(0, 0, 0, 0)
                .to_zoned(tz.clone())
                .map_err(|_| {
                    AiError::InvalidConfiguration("cannot resolve next local day start".to_owned())
                })?
                .timestamp()
                .as_second();
            Ok(ComputedTimeBucket {
                start,
                end,
                label: format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
            })
        }
    }
}

fn local_hour_key(ts: i64, tz: &TimeZone) -> Option<(Date, i8, i32)> {
    let zoned = Timestamp::from_second(ts).ok()?.to_zoned(tz.clone());
    Some((zoned.date(), zoned.hour(), zoned.offset().seconds()))
}

fn format_zoned_rfc3339(zoned: &jiff::Zoned) -> String {
    let dt = zoned.datetime();
    let offset_secs = zoned.offset().seconds();
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let abs = offset_secs.unsigned_abs();
    let off_h = abs / 3600;
    let off_m = (abs % 3600) / 60;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        sign,
        off_h,
        off_m
    )
}
