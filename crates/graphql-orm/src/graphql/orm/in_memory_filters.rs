//! Pure-Rust in-memory scalar filter evaluators used by generated fallback query paths.

/// Evaluate a string filter in memory for fallback query paths.
pub fn string_filter_matches(
    value: Option<&str>,
    filter: &crate::graphql::filters::StringFilter,
) -> bool {
    if let Some(is_null) = filter.is_null
        && value.is_none() != is_null
    {
        return false;
    }

    let Some(value) = value else {
        return filter.eq.is_none()
            && filter.ne.is_none()
            && filter.contains.is_none()
            && filter.starts_with.is_none()
            && filter.ends_with.is_none()
            && filter.in_list.is_none()
            && filter.not_in.as_ref().is_none_or(Vec::is_empty)
            && filter.similar.is_none();
    };

    if filter
        .eq
        .as_deref()
        .is_some_and(|expected| value != expected)
    {
        return false;
    }
    if filter
        .ne
        .as_deref()
        .is_some_and(|expected| value == expected)
    {
        return false;
    }

    let lower_value = value.to_ascii_lowercase();
    if filter
        .contains
        .as_deref()
        .is_some_and(|needle| !lower_value.contains(&needle.to_ascii_lowercase()))
    {
        return false;
    }
    if filter
        .starts_with
        .as_deref()
        .is_some_and(|needle| !lower_value.starts_with(&needle.to_ascii_lowercase()))
    {
        return false;
    }
    if filter
        .ends_with
        .as_deref()
        .is_some_and(|needle| !lower_value.ends_with(&needle.to_ascii_lowercase()))
    {
        return false;
    }
    if filter
        .in_list
        .as_ref()
        .is_some_and(|list| !list.iter().any(|candidate| candidate == value))
    {
        return false;
    }
    if filter
        .not_in
        .as_ref()
        .is_some_and(|list| list.iter().any(|candidate| candidate == value))
    {
        return false;
    }
    if filter
        .similar
        .as_ref()
        .is_some_and(|similar| !lower_value.contains(&similar.value.to_ascii_lowercase()))
    {
        return false;
    }

    true
}

/// Evaluate an integer filter in memory for fallback query paths.
pub fn int_filter_matches(value: Option<i64>, filter: &crate::graphql::filters::IntFilter) -> bool {
    if let Some(is_null) = filter.is_null
        && value.is_none() != is_null
    {
        return false;
    }
    let Some(value) = value else {
        return filter.eq.is_none()
            && filter.ne.is_none()
            && filter.lt.is_none()
            && filter.lte.is_none()
            && filter.gt.is_none()
            && filter.gte.is_none()
            && filter.in_list.is_none()
            && filter.not_in.as_ref().is_none_or(Vec::is_empty);
    };

    if filter.eq.is_some_and(|expected| value != expected as i64) {
        return false;
    }
    if filter.ne.is_some_and(|expected| value == expected as i64) {
        return false;
    }
    if filter.lt.is_some_and(|expected| value >= expected as i64) {
        return false;
    }
    if filter.lte.is_some_and(|expected| value > expected as i64) {
        return false;
    }
    if filter.gt.is_some_and(|expected| value <= expected as i64) {
        return false;
    }
    if filter.gte.is_some_and(|expected| value < expected as i64) {
        return false;
    }
    if filter
        .in_list
        .as_ref()
        .is_some_and(|list| !list.iter().any(|candidate| value == *candidate as i64))
    {
        return false;
    }
    if filter
        .not_in
        .as_ref()
        .is_some_and(|list| list.iter().any(|candidate| value == *candidate as i64))
    {
        return false;
    }

    true
}

/// Evaluate exact signed64 operands without narrowing. Empty inclusion is false;
/// empty exclusion is a no-op.
pub fn int64_filter_matches(
    value: Option<i64>,
    filter: &crate::graphql::filters::Int64Filter,
) -> Option<bool> {
    if filter.validate().is_err() {
        return Some(false);
    }
    if filter.in_list.as_ref().is_some_and(Vec::is_empty) {
        return Some(false);
    }
    if let Some(is_null) = filter.is_null
        && value.is_none() != is_null
    {
        return Some(false);
    }
    let Some(value) = value else {
        let has_comparison = filter.eq.is_some()
            || filter.ne.is_some()
            || filter.lt.is_some()
            || filter.lte.is_some()
            || filter.gt.is_some()
            || filter.gte.is_some()
            || filter.in_list.as_ref().is_some_and(|v| !v.is_empty())
            || filter.not_in.as_ref().is_some_and(|v| !v.is_empty());
        // isNull was evaluated first: a definite FALSE dominates UNKNOWN
        // within this atom's conjunction, exactly as SQL AND does.
        return if has_comparison { None } else { Some(true) };
    };

    if filter.eq.is_some_and(|expected| value != expected) {
        return Some(false);
    }
    if filter.ne.is_some_and(|expected| value == expected) {
        return Some(false);
    }
    if filter.lt.is_some_and(|expected| value >= expected) {
        return Some(false);
    }
    if filter.lte.is_some_and(|expected| value > expected) {
        return Some(false);
    }
    if filter.gt.is_some_and(|expected| value <= expected) {
        return Some(false);
    }
    if filter.gte.is_some_and(|expected| value < expected) {
        return Some(false);
    }
    if filter
        .in_list
        .as_ref()
        .is_some_and(|list| !list.contains(&value))
    {
        return Some(false);
    }
    if filter
        .not_in
        .as_ref()
        .is_some_and(|list| list.contains(&value))
    {
        return Some(false);
    }

    Some(true)
}

/// Evaluate a UUID filter in memory for fallback query paths.
pub fn uuid_filter_matches(
    value: Option<uuid::Uuid>,
    filter: &crate::graphql::filters::UuidFilter,
) -> bool {
    if let Some(is_null) = filter.is_null
        && value.is_none() != is_null
    {
        return false;
    }
    let Some(value) = value else {
        return filter.eq.is_none()
            && filter.ne.is_none()
            && filter.in_list.is_none()
            && filter.not_in.as_ref().is_none_or(Vec::is_empty);
    };
    if filter.eq.is_some_and(|expected| value != expected) {
        return false;
    }
    if filter.ne.is_some_and(|expected| value == expected) {
        return false;
    }
    if filter
        .in_list
        .as_ref()
        .is_some_and(|list| !list.contains(&value))
    {
        return false;
    }
    if filter
        .not_in
        .as_ref()
        .is_some_and(|list| list.contains(&value))
    {
        return false;
    }
    true
}

/// Evaluate a boolean filter in memory for fallback query paths.
pub fn bool_filter_matches(
    value: Option<bool>,
    filter: &crate::graphql::filters::BoolFilter,
) -> bool {
    if let Some(is_null) = filter.is_null
        && value.is_none() != is_null
    {
        return false;
    }
    let Some(value) = value else {
        return filter.eq.is_none() && filter.ne.is_none();
    };
    if filter.eq.is_some_and(|expected| value != expected) {
        return false;
    }
    if filter.ne.is_some_and(|expected| value == expected) {
        return false;
    }
    true
}

/// Evaluate a date-string filter in memory for fallback query paths.
pub fn date_filter_matches(
    value: Option<&str>,
    filter: &crate::graphql::filters::DateFilter,
) -> bool {
    date_filter_matches_at(value, filter, super::CalendarDate::today_utc())
}

/// Evaluate a date filter at one deterministic calendar anchor.
///
/// This is public only for generated SQLite fallback code and tests.
#[doc(hidden)]
pub fn date_filter_matches_at(
    value: Option<&str>,
    filter: &crate::graphql::filters::DateFilter,
    today: super::CalendarDate,
) -> bool {
    date_filter_truth_at(value, filter, today) == Some(true)
}

/// Encode an opted-in SQLite timestamp as the SQLx text binder does.
#[cfg(all(feature = "sqlite", feature = "time"))]
#[doc(hidden)]
pub fn sqlite_offset_datetime_text(value: &time::OffsetDateTime) -> Option<String> {
    value
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// Evaluate a date filter with SQL's true/false/unknown semantics.
#[doc(hidden)]
pub fn date_filter_truth_at(
    value: Option<&str>,
    filter: &crate::graphql::filters::DateFilter,
    today: super::CalendarDate,
) -> Option<bool> {
    if filter.validate().is_err() {
        return Some(false);
    }
    if let Some(is_null) = filter.is_null
        && value.is_none() != is_null
    {
        return Some(false);
    }
    let Some(value) = value else {
        return if date_filter_has_value_predicate(filter) {
            None
        } else {
            Some(true)
        };
    };

    if filter
        .eq
        .as_deref()
        .is_some_and(|expected| value != expected)
    {
        return Some(false);
    }
    if filter
        .ne
        .as_deref()
        .is_some_and(|expected| value == expected)
    {
        return Some(false);
    }
    if filter
        .lt
        .as_deref()
        .is_some_and(|expected| value >= expected)
    {
        return Some(false);
    }
    if filter
        .lte
        .as_deref()
        .is_some_and(|expected| value > expected)
    {
        return Some(false);
    }
    if filter
        .gt
        .as_deref()
        .is_some_and(|expected| value <= expected)
    {
        return Some(false);
    }
    if filter
        .gte
        .as_deref()
        .is_some_and(|expected| value < expected)
    {
        return Some(false);
    }
    if let Some(range) = &filter.between
        && (value < range.start.as_str() || value > range.end.as_str())
    {
        return Some(false);
    }

    if filter.has_calendar_predicate() {
        use crate::temporal;

        let Some((value, _)) = temporal::parse_calendar(value) else {
            return Some(false);
        };
        let value = value.ordering_key();
        let Some(today_start) = today.midnight_at(0) else {
            return Some(false);
        };
        let Some(tomorrow_start) = today.midnight_at(1) else {
            return Some(false);
        };

        if filter.in_past == Some(true) && value >= today_start {
            return Some(false);
        }
        if filter.in_future == Some(true) && value < tomorrow_start {
            return Some(false);
        }
        if filter.is_today == Some(true) && !(today_start..tomorrow_start).contains(&value) {
            return Some(false);
        }
        if let Some(days) = filter.recent_days {
            let Some(lower) = today.midnight_at(1 - days) else {
                return Some(false);
            };
            if value < lower || value >= tomorrow_start {
                return Some(false);
            }
        }
        if let Some(days) = filter.within_days {
            let Some(upper) = today.midnight_at(days) else {
                return Some(false);
            };
            if value < today_start || value >= upper {
                return Some(false);
            }
        }
        if let Some(relative) = &filter.gte_relative {
            let Some(lower) = today.midnight_at(relative.days) else {
                return Some(false);
            };
            if value < lower {
                return Some(false);
            }
        }
        if let Some(relative) = &filter.lte_relative {
            let Some(upper) = today.midnight_at(relative.days.saturating_add(1)) else {
                return Some(false);
            };
            if value >= upper {
                return Some(false);
            }
        }
    }

    Some(true)
}

fn date_filter_has_value_predicate(filter: &crate::graphql::filters::DateFilter) -> bool {
    filter.eq.is_some()
        || filter.ne.is_some()
        || filter.lt.is_some()
        || filter.lte.is_some()
        || filter.gt.is_some()
        || filter.gte.is_some()
        || filter.between.is_some()
        || filter.has_calendar_predicate()
}
