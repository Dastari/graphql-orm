use jiff::civil::date;
use jiff::tz::TimeZone;

use super::time_bucket::parse_iana_timezone;
use super::{
    AiUsageRollupQuery, AiUsageRollupQueryInput, AiUsageTimeBucket,
    MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS, compute_time_bucket,
};

fn utc_ts(y: i16, mo: i8, d: i8, h: i8, mi: i8, s: i8) -> i64 {
    date(y, mo, d)
        .at(h, mi, s, 0)
        .to_zoned(TimeZone::UTC)
        .unwrap()
        .timestamp()
        .as_second()
}

#[test]
fn rollup_query_rejects_fixed_offsets_and_overlong_intervals() {
    assert!(
        AiUsageRollupQuery::try_from(
            AiUsageRollupQueryInput::new(1_700_000_000, 1_700_003_600)
                .with_time_bucket(AiUsageTimeBucket::Hour)
                .with_timezone("+05:00")
        )
        .is_err()
    );
    assert!(
        AiUsageRollupQuery::try_from(
            AiUsageRollupQueryInput::new(100, 100 + MAXIMUM_AI_USAGE_ROLLUP_INTERVAL_SECONDS + 1)
                .with_time_bucket(AiUsageTimeBucket::Day)
                .with_timezone("UTC")
        )
        .is_err()
    );
}

#[test]
fn iana_dst_spring_forward_and_fall_back_buckets_are_exact() {
    let (ny, ny_name) = parse_iana_timezone("America/New_York").unwrap();
    assert_eq!(ny_name, "America/New_York");

    // 2026-03-08 is US spring-forward (23-hour local day).
    let spring_ts = utc_ts(2026, 3, 8, 12, 0, 0);
    let spring_day = compute_time_bucket(spring_ts, AiUsageTimeBucket::Day, &ny).unwrap();
    assert_eq!(spring_day.label, "2026-03-08");
    assert_eq!(spring_day.end - spring_day.start, 23 * 3600);

    // 2026-11-01 is US fall-back (25-hour local day).
    // 05:30Z = 01:30 EDT (-04:00), 06:30Z = 01:30 EST (-05:00).
    let first_1am = utc_ts(2026, 11, 1, 5, 30, 0);
    let second_1am = utc_ts(2026, 11, 1, 6, 30, 0);
    let fall_day = compute_time_bucket(first_1am, AiUsageTimeBucket::Day, &ny).unwrap();
    assert_eq!(fall_day.label, "2026-11-01");
    assert_eq!(fall_day.end - fall_day.start, 25 * 3600);

    let hour_edt = compute_time_bucket(first_1am, AiUsageTimeBucket::Hour, &ny).unwrap();
    let hour_est = compute_time_bucket(second_1am, AiUsageTimeBucket::Hour, &ny).unwrap();
    assert_ne!(hour_edt.start, hour_est.start);
    assert_eq!(hour_edt.end, hour_est.start);
    assert_eq!(hour_edt.label, "2026-11-01T01:00:00-04:00");
    assert_eq!(hour_est.label, "2026-11-01T01:00:00-05:00");

    // Half-hour timezone: Asia/Kolkata (+05:30).
    let (kolkata, _) = parse_iana_timezone("Asia/Kolkata").unwrap();
    let kolkata_ts = utc_ts(2026, 6, 1, 6, 45, 0);
    let kolkata_hour = compute_time_bucket(kolkata_ts, AiUsageTimeBucket::Hour, &kolkata).unwrap();
    assert_eq!(kolkata_hour.label, "2026-06-01T12:00:00+05:30");
    assert_eq!(kolkata_hour.end - kolkata_hour.start, 3600);

    // 30-minute DST jump: Australia/Lord_Howe springs forward 02:00 -> 02:30 on 2026-10-04.
    let (lord_howe, _) = parse_iana_timezone("Australia/Lord_Howe").unwrap();
    let lh_ts = utc_ts(2026, 10, 3, 15, 35, 0);
    let lh_hour = compute_time_bucket(lh_ts, AiUsageTimeBucket::Hour, &lord_howe).unwrap();
    assert_eq!(lh_hour.label, "2026-10-04T02:30:00+11:00");
    assert_eq!(lh_hour.end - lh_hour.start, 1800);

    // Midnight spring-forward: America/Havana skips 2026-03-08 00:00 -> 01:00.
    let (havana, _) = parse_iana_timezone("America/Havana").unwrap();
    let havana_ts = utc_ts(2026, 3, 8, 12, 0, 0);
    let havana_day = compute_time_bucket(havana_ts, AiUsageTimeBucket::Day, &havana).unwrap();
    assert_eq!(havana_day.label, "2026-03-08");
    assert_eq!(havana_day.end - havana_day.start, 23 * 3600);
}
