//! Budget period windowing and timestamp canonicalization.

use time::{Date, Month, OffsetDateTime};

use crate::AiError;

#[derive(Clone, Debug)]
pub(crate) struct BudgetPeriod {
    pub(crate) key: String,
    pub(crate) started_at: i64,
    pub(crate) ends_at: i64,
}

pub(crate) fn budget_period(interval: &str, now: OffsetDateTime) -> Result<BudgetPeriod, AiError> {
    let timestamp = now.unix_timestamp();
    match interval {
        "minute" => fixed_period("minute", timestamp, 60),
        "hour" => fixed_period("hour", timestamp, 3_600),
        "day" => fixed_period("day", timestamp, 86_400),
        "month" => month_period(now),
        "lifetime" => Ok(BudgetPeriod {
            key: "lifetime".to_owned(),
            started_at: 0,
            ends_at: i64::MAX,
        }),
        _ => Err(AiError::InvalidConfiguration(
            "unknown AI budget interval".to_owned(),
        )),
    }
}

fn fixed_period(prefix: &str, timestamp: i64, seconds: i64) -> Result<BudgetPeriod, AiError> {
    let started_at = timestamp
        .div_euclid(seconds)
        .checked_mul(seconds)
        .ok_or_else(|| AiError::InvalidConfiguration("AI budget period overflow".to_owned()))?;
    let ends_at = started_at
        .checked_add(seconds)
        .ok_or_else(|| AiError::InvalidConfiguration("AI budget period overflow".to_owned()))?;
    Ok(BudgetPeriod {
        key: format!("{prefix}:{started_at}"),
        started_at,
        ends_at,
    })
}

fn month_period(now: OffsetDateTime) -> Result<BudgetPeriod, AiError> {
    let date = now.date();
    let year = date.year();
    let month = date.month();
    let start = Date::from_calendar_date(year, month, 1)
        .map_err(|_| AiError::InvalidConfiguration("invalid AI budget month".to_owned()))?
        .midnight()
        .assume_utc();
    let (next_year, next_month) = if month == Month::December {
        (
            year.checked_add(1).ok_or_else(|| {
                AiError::InvalidConfiguration("AI budget month overflow".to_owned())
            })?,
            Month::January,
        )
    } else {
        (year, month.next())
    };
    let end = Date::from_calendar_date(next_year, next_month, 1)
        .map_err(|_| AiError::InvalidConfiguration("invalid AI budget month".to_owned()))?
        .midnight()
        .assume_utc();
    Ok(BudgetPeriod {
        key: format!("month:{year:04}-{:02}", u8::from(month)),
        started_at: start.unix_timestamp(),
        ends_at: end.unix_timestamp(),
    })
}

pub(super) fn canonical_second(value: OffsetDateTime) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(value.unix_timestamp())
        .expect("an existing OffsetDateTime unix timestamp remains representable")
}
