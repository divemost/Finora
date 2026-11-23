//! Dates the way the TypeScript app handles them: `new Date().toISOString()` and `Date.parse` for the forms that occur in sync
//! files and in what servers send. The clock itself is the caller's (a scenario fixes it).

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

/// `Date.parse` for `2015-10-21T07:28:00.000Z` and `Wed, 21 Oct 2015 07:28:00 GMT`, in ms; 0 for anything else.
pub fn parse_date(text: &str) -> f64 {
    parse_ms(text).map_or(0.0, |ms| ms as f64)
}

/// The same, `None` for anything else (JavaScript's `NaN`).
pub fn parse_ms(text: &str) -> Option<i64> {
    let t = text.trim();
    let months = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let number = |s: &str| s.parse::<i64>().ok();
    let parts: Vec<&str> = t.split(|c: char| c.is_whitespace() || c == ',').filter(|p| !p.is_empty()).collect();
    let (y, m, d, clock) = if parts.len() >= 5 && parts[0].len() == 3 && !parts[0].as_bytes()[0].is_ascii_digit() {
        let month = months.iter().position(|n| parts[2].to_ascii_lowercase().starts_with(n));
        (number(parts[3]), month.map(|m| m as i64 + 1), number(parts[1]), parts[4])
    } else if let Some((date, clock)) = t.split_once(['T', ' ']) {
        let mut it = date.split('-');
        (it.next().and_then(number), it.next().and_then(number), it.next().and_then(number), clock.trim_end_matches('Z'))
    } else {
        return None;
    };
    let mut c = clock.split(':');
    let (h, mi) = (c.next().and_then(number)?, c.next().and_then(number)?);
    let last = c.next().unwrap_or("0").split(['+', '-']).next().unwrap_or("0");
    let (secs, fraction) = last.split_once('.').unwrap_or((last, ""));
    let secs = number(secs)?;
    let millis = format!("{fraction:0<3}")[..3].parse::<i64>().unwrap_or(0);
    let (y, m, d) = (y?, m?, d?);
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some((((days * 24 + h) * 60 + mi) * 60 + secs) * 1000 + millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_and_parse_agree() {
        assert_eq!(iso(1_794_650_400_000), "2026-11-14T10:00:00.000Z");
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(parse_ms("2026-11-14T10:00:00.250Z"), Some(1_794_650_400_250));
        assert_eq!(parse_ms("Sat, 14 Nov 2026 10:00:00 GMT"), Some(1_794_650_400_000));
        assert_eq!(parse_ms("yesterday"), None);
        assert_eq!(parse_date("nope"), 0.0);
    }
}
