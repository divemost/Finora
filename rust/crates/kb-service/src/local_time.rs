//! A timestamp of the book (UTC, as the operations write it) in the person's own time zone.
use chrono::{DateTime, FixedOffset, Local, SecondsFormat, TimeZone};

/// `at` (an RFC 3339 timestamp such as `2026-11-20T23:30:00.000Z`) as local `YYYY-MM-DDTHH:MM:SS`, in the offset the operating
/// system has for that moment. `None` when `at` is not a timestamp.
pub fn to_local_iso(at: &str) -> Option<String> {
    in_zone(at, &Local)
}

fn in_zone<Tz: TimeZone>(at: &str, zone: &Tz) -> Option<String> {
    let parsed: DateTime<FixedOffset> = DateTime::parse_from_rfc3339(at).ok()?;
    let local = parsed.with_timezone(zone).naive_local();
    Some(local.and_utc().to_rfc3339_opts(SecondsFormat::Secs, false).trim_end_matches("+00:00").to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timestamp_moves_to_the_zone_and_may_change_day() {
        let plus_two = FixedOffset::east_opt(2 * 3600).unwrap();
        assert_eq!(in_zone("2026-11-20T23:30:00.000Z", &plus_two).as_deref(), Some("2026-11-21T01:30:00"));
        let minus_five = FixedOffset::west_opt(5 * 3600).unwrap();
        assert_eq!(in_zone("2026-01-01T02:00:00Z", &minus_five).as_deref(), Some("2025-12-31T21:00:00"));
        assert_eq!(in_zone("not a time", &plus_two), None);
    }

    #[test]
    fn the_system_zone_gives_a_local_timestamp() {
        let local = to_local_iso("2026-06-01T12:00:00Z").unwrap();
        assert_eq!(local.len(), 19);
        assert!(local.starts_with("2026-06-01T") || local.starts_with("2026-05-31T") || local.starts_with("2026-06-02T"));
    }
}
