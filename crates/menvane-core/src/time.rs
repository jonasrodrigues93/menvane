//! Dates without dependencies: ISO 8601 -> unix ms, and relative durations like `12h`, `7d`, `2w`.

const MS_PER_HOUR: f64 = 3_600_000.0;
const MS_PER_DAY: f64 = 86_400_000.0;

/// Days since 1970-01-01 for a Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `2026-09-23T15:38:56.040Z`, `2026-09-23T15:38:56+02:00`, `2026-09-23T15:38:56`.
pub fn parse_iso8601_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut rest = &s[19..];
    let mut ms = 0i64;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits: String = frac.chars().take_while(|c| c.is_ascii_digit()).collect();
        rest = &frac[digits.len()..];
        let padded = format!("{digits:0<3}");
        ms = padded[..3].parse().ok()?;
    }
    let offset_min = match rest {
        "" | "Z" | "z" => 0,
        o if o.len() == 6 && (o.starts_with('+') || o.starts_with('-')) => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            sign * (o[1..3].parse::<i64>().ok()? * 60 + o[4..6].parse::<i64>().ok()?)
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset_min * 60;
    Some(secs * 1000 + ms)
}

/// UTC date `YYYY-MM-DD` for a timestamp in unix ms.
pub fn date_utc(ms: i64) -> String {
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Relative duration: `30m`, `12h`, `7d`, `2w`. Returns milliseconds.
pub fn parse_duration_ms(s: &str) -> Option<i64> {
    let s = s.trim().to_lowercase();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: f64 = num.parse().ok()?;
    let ms = match unit {
        "m" | "min" => n * 60_000.0,
        "h" => n * MS_PER_HOUR,
        "d" => n * MS_PER_DAY,
        "w" => n * 7.0 * MS_PER_DAY,
        _ => return None,
    };
    (ms > 0.0).then_some(ms as i64)
}

/// Instante atual em milissegundos unix (UTC).
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Formats a unix timestamp in milliseconds as `YYYY-MM-DD HH:MM:SS[+-]HHMM` in local time,
/// falling back to UTC `+0000` when the local offset is indeterminate.
pub fn format_local_or_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let nanos = (ms.rem_euclid(1000) * 1_000_000) as u32;
    let utc = time::OffsetDateTime::from_unix_timestamp(secs)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
        .replace_nanosecond(nanos)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let dt = time::UtcOffset::local_offset_at(utc).map(|offset| utc.to_offset(offset)).unwrap_or(utc);
    let format = time::macros::format_description!(
        "[year]-[month repr:numerical]-[day] [hour repr:24]:[minute]:[second][offset_hour sign:mandatory][offset_minute]"
    );
    dt.format(&format).unwrap_or_else(|_| "1970-01-01 00:00:00+0000".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_variants() {
        assert_eq!(parse_iso8601_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_ms("2026-09-23T15:38:56.040Z"), Some(1_790_177_936_040));
        assert_eq!(parse_iso8601_ms("2026-09-23T17:38:56.040+02:00"), Some(1_790_177_936_040));
        assert_eq!(parse_iso8601_ms("2026-09-23T15:38:56.04012345Z"), Some(1_790_177_936_040));
        assert_eq!(parse_iso8601_ms("2026-09-23T15:38:56"), Some(1_790_177_936_000));
        assert_eq!(parse_iso8601_ms("ontem"), None);
    }

    #[test]
    fn dates() {
        assert_eq!(date_utc(0), "1970-01-01");
        assert_eq!(date_utc(1_790_177_936_040), "2026-09-23");
        assert_eq!(date_utc(parse_iso8601_ms("2024-02-29T23:59:59Z").unwrap()), "2024-02-29");
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration_ms("7d"), Some(7 * 86_400_000));
        assert_eq!(parse_duration_ms("12h"), Some(12 * 3_600_000));
        assert_eq!(parse_duration_ms("2w"), Some(14 * 86_400_000));
        assert_eq!(parse_duration_ms("30m"), Some(1_800_000));
        assert_eq!(parse_duration_ms("7"), None);
        assert_eq!(parse_duration_ms("0d"), None);
        assert_eq!(parse_duration_ms("3x"), None);
    }

    #[test]
    fn format_local_or_utc_pattern() {
        let formatted = format_local_or_utc(1_791_820_430_000); // 2026-10-12 ...
        // Expected layout: YYYY-MM-DD HH:MM:SS[+-]HHMM (24 chars)
        assert_eq!(formatted.len(), 24, "formatted date length: {formatted}");
        assert_eq!(&formatted[4..5], "-");
        assert_eq!(&formatted[7..8], "-");
        assert_eq!(&formatted[10..11], " ");
        assert_eq!(&formatted[13..14], ":");
        assert_eq!(&formatted[16..17], ":");
        let sign = &formatted[19..20];
        assert!(sign == "+" || sign == "-", "offset sign {sign:?}");
    }
}
