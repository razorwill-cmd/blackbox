//! Text formatting shared by every page. Pure functions, tested natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use std::cell::Cell;

thread_local! {
    static LOCAL: Cell<bool> = const { Cell::new(false) };
}

/// Show times in this computer's time zone instead of UTC.
pub fn use_local_time(local: bool) {
    LOCAL.with(|l| l.set(local));
}

/// The zone times are shown in, for labels: "UTC" or "local".
pub fn zone() -> &'static str {
    if LOCAL.with(Cell::get) {
        "local"
    } else {
        "UTC"
    }
}

/// Milliseconds moved into the display zone.
fn shift(ms: i64) -> i64 {
    if LOCAL.with(Cell::get) {
        ms - offset_minutes(ms) * 60_000
    } else {
        ms
    }
}

/// Minutes UTC is ahead of local time at `ms`, as JavaScript reports it.
#[cfg(target_arch = "wasm32")]
fn offset_minutes(ms: i64) -> i64 {
    js_sys::Date::new(&(ms as f64).into()).get_timezone_offset() as i64
}

#[cfg(not(target_arch = "wasm32"))]
fn offset_minutes(_: i64) -> i64 {
    0
}

pub fn time(ms: i64) -> String {
    let ms = shift(ms);
    let sec = ms.div_euclid(1000).rem_euclid(86400);
    format!("{:02}:{:02}:{:02}", sec / 3600, sec / 60 % 60, sec % 60)
}

/// `YYYY-MM-DD HH:MM` in the display zone, for times that may be days apart.
pub fn date_time(ms: i64) -> String {
    let ms = shift(ms);
    let days = ms.div_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    let sec = ms.div_euclid(1000).rem_euclid(86400);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        sec / 3600,
        sec / 60 % 60
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// A total built from `known` of `expected` values: "—" when nothing is
/// known, "≥ x" when only part is, so unknown is never shown as zero.
pub fn bounded(known: u64, expected: u64, value: String) -> String {
    if known == 0 {
        "—".into()
    } else if known < expected {
        format!("≥ {value}")
    } else {
        value
    }
}

pub fn dollars(micros: u64) -> String {
    let amount = format!("${}.{:06}", micros / 1_000_000, micros % 1_000_000);
    let len = amount.trim_end_matches('0').len().max(amount.len() - 4);
    amount[..len].to_owned()
}

pub fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (i, c) in digits.char_indices() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(c);
    }
    result
}

/// A byte count in the largest binary unit that keeps the figure at least 1.
pub fn bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if value < 1024 {
        return format!("{value} B");
    }
    let mut amount = value as f64 / 1024.0;
    let mut unit = 0;
    while amount >= 1024.0 && unit < UNITS.len() - 1 {
        amount /= 1024.0;
        unit += 1;
    }
    format!("{amount:.1} {}", UNITS[unit])
}

/// The short form of a snapshot hash shown in tables.
pub fn short(hash: &str) -> &str {
    hash.get(..12).unwrap_or(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_times_are_utc() {
        assert_eq!(time(0), "00:00:00");
        assert_eq!(date_time(0), "1970-01-01 00:00");
        // 2026-12-11 09:48:04 UTC
        assert_eq!(date_time(1_796_982_484_000), "2026-12-11 09:48");
        assert_eq!(date_time(951_782_400_000), "2000-02-29 00:00");
        assert_eq!(date_time(-86_400_000), "1969-12-31 00:00");
    }

    #[test]
    fn partial_totals_are_lower_bounds_and_unknown_is_not_zero() {
        assert_eq!(bounded(0, 3, "0".into()), "—");
        assert_eq!(bounded(2, 3, "10".into()), "≥ 10");
        assert_eq!(bounded(3, 3, "10".into()), "10");
        // A response may report usage without being expected to.
        assert_eq!(bounded(4, 3, "10".into()), "10");
    }

    #[test]
    fn money_and_counts() {
        assert_eq!(dollars(34_800), "$0.0348");
        assert_eq!(dollars(1_500_000), "$1.50");
        assert_eq!(dollars(0), "$0.00");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(count(12), "12");
    }

    #[test]
    fn byte_sizes() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(512 << 20), "512.0 MiB");
        assert_eq!(bytes(3 << 30), "3.0 GiB");
        assert_eq!(short("0123456789abcdef"), "0123456789ab");
        assert_eq!(short("abc"), "abc");
    }
}
