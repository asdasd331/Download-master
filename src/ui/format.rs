//! Human-readable formatting helpers (sizes, speeds, ETAs, dates).

const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];

/// `1536` -> `"1.50 KiB"`. Binary units, three significant digits.
pub fn human_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    // Avoid "1024 KiB" caused by rounding: promote to the next unit instead.
    if value >= 1023.5 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = if value < 9.995 {
        2
    } else if value < 99.95 {
        1
    } else {
        0
    };
    format!("{value:.decimals$} {}", UNITS[unit])
}

/// Size column: unknown totals are shown as "Unknown".
pub fn human_size(total: Option<u64>) -> String {
    match total {
        Some(t) => human_bytes(t),
        None => "Unknown".to_owned(),
    }
}

/// Bytes per second -> `"1.50 MiB/s"`.
pub fn human_speed(bytes_per_sec: u64) -> String {
    format!("{}/s", human_bytes(bytes_per_sec))
}

/// Seconds left, or None when it cannot be computed (unknown total or zero speed).
pub fn eta_secs(total: Option<u64>, downloaded: u64, speed_bps: u64) -> Option<u64> {
    let remaining = total?.saturating_sub(downloaded);
    if remaining == 0 {
        return Some(0);
    }
    if speed_bps == 0 {
        return None;
    }
    Some(remaining.div_ceil(speed_bps))
}

/// ETA text: "—" when the total is unknown, "∞" when stalled, otherwise e.g. "3m 05s".
pub fn human_eta(total: Option<u64>, downloaded: u64, speed_bps: u64) -> String {
    if total.is_none() {
        return "—".to_owned();
    }
    match eta_secs(total, downloaded, speed_bps) {
        None => "∞".to_owned(),
        Some(s) => human_duration(s),
    }
}

pub fn human_duration(secs: u64) -> String {
    const MIN: u64 = 60;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    if secs < MIN {
        format!("{secs}s")
    } else if secs < HOUR {
        format!("{}m {:02}s", secs / MIN, secs % MIN)
    } else if secs < DAY {
        format!("{}h {:02}m", secs / HOUR, secs % HOUR / MIN)
    } else if secs < 100 * DAY {
        format!("{}d {}h", secs / DAY, secs % DAY / HOUR)
    } else {
        "> 99d".to_owned()
    }
}

/// Unix seconds (+ UTC offset in seconds) -> "YYYY-MM-DD HH:MM".
pub fn format_date(unix_secs: i64, offset_secs: i64) -> String {
    let t = unix_secs.saturating_add(offset_secs);
    let days = t.div_euclid(86_400);
    let rem = t.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

/// Days since 1970-01-01 for a proleptic Gregorian civil date (Howard Hinnant's algorithm).
#[cfg(any(windows, test))]
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Local UTC offset in seconds in effect at the instant `unix_secs`, DST included
/// (0 when it cannot be determined, which shows UTC).
#[cfg(windows)]
pub fn local_offset_at(unix_secs: i64) -> i64 {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToSystemTime(ft: *const FileTime, st: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(tz: *const c_void, utc: *const SystemTime, local: *mut SystemTime) -> i32;
    }

    // FILETIME counts 100 ns ticks since 1601-01-01.
    const UNIX_TO_FILETIME_SECS: i64 = 11_644_473_600;
    let ticks = match unix_secs.checked_add(UNIX_TO_FILETIME_SECS).and_then(|s| s.checked_mul(10_000_000)) {
        Some(t) if t >= 0 => t as u64,
        _ => return 0,
    };
    let ft = FileTime { low: ticks as u32, high: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SystemTime::default(), SystemTime::default());
    // SAFETY: both structs mirror the Win32 FILETIME / SYSTEMTIME layouts (plain integers) and the
    // calls only read `ft` / `utc` and write into the structs we pass. A null time zone means
    // "the current time zone", whose DST rules are applied for the given date.
    let ok = unsafe {
        FileTimeToSystemTime(&ft, &mut utc) != 0 && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    if !ok {
        return 0;
    }
    let to_secs = |t: &SystemTime| {
        days_from_civil(i64::from(t.year), i64::from(t.month), i64::from(t.day)) * 86_400
            + i64::from(t.hour) * 3600
            + i64::from(t.minute) * 60
            + i64::from(t.second)
    };
    to_secs(&local) - to_secs(&utc)
}

/// Platforms whose `libc::tm` has the `tm_gmtoff` field.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
pub fn local_offset_at(unix_secs: i64) -> i64 {
    // `time_t` is `i64` on 64-bit targets (the conversion cannot fail there) but `i32` on some.
    #[allow(irrefutable_let_patterns)]
    let Ok(t) = libc::time_t::try_from(unix_secs) else { return 0 };
    // SAFETY: `localtime_r` only reads the `time_t` we pass and writes into the `tm` we pass; a
    // zeroed `tm` is a valid initial value for it.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        i64::from(tm.tm_gmtoff)
    }
}

/// Other platforms: show UTC.
#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
pub fn local_offset_at(_unix_secs: i64) -> i64 {
    0
}

/// Unix seconds -> "YYYY-MM-DD HH:MM" in the local time zone.
pub fn format_local_date(unix_secs: i64) -> String {
    format_date(unix_secs, local_offset_at(unix_secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;

    #[test]
    fn bytes_small() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1), "1 B");
        assert_eq!(human_bytes(1023), "1023 B");
    }

    #[test]
    fn bytes_units_and_precision() {
        assert_eq!(human_bytes(KIB), "1.00 KiB");
        assert_eq!(human_bytes(1536), "1.50 KiB");
        assert_eq!(human_bytes(10 * KIB), "10.0 KiB");
        assert_eq!(human_bytes(150 * KIB), "150 KiB");
        assert_eq!(human_bytes(MIB), "1.00 MiB");
        assert_eq!(human_bytes(5 * GIB + GIB / 2), "5.50 GiB");
        assert_eq!(human_bytes(GIB * 1024), "1.00 TiB");
    }

    #[test]
    fn bytes_rounding_never_shows_1024() {
        assert_eq!(human_bytes(MIB - 1), "1.00 MiB");
        assert_eq!(human_bytes(GIB - 1), "1.00 GiB");
        // 9.999 KiB must not print as "10.00 KiB".
        assert_eq!(human_bytes(10 * KIB - 1), "10.0 KiB");
        assert_eq!(human_bytes(100 * KIB - 1), "100 KiB");
    }

    #[test]
    fn bytes_huge() {
        assert_eq!(human_bytes(u64::MAX), "16.0 EiB");
        assert_eq!(human_bytes(1 << 60), "1.00 EiB");
        assert_eq!(human_bytes(1 << 50), "1.00 PiB");
    }

    #[test]
    fn size_unknown() {
        assert_eq!(human_size(None), "Unknown");
        assert_eq!(human_size(Some(0)), "0 B");
        assert_eq!(human_size(Some(2 * MIB)), "2.00 MiB");
    }

    #[test]
    fn speed() {
        assert_eq!(human_speed(0), "0 B/s");
        assert_eq!(human_speed(512), "512 B/s");
        assert_eq!(human_speed(3 * MIB / 2), "1.50 MiB/s");
        assert_eq!(human_speed(u64::MAX), "16.0 EiB/s");
    }

    #[test]
    fn eta_edge_cases() {
        // Unknown total.
        assert_eq!(human_eta(None, 100, 100), "—");
        assert_eq!(eta_secs(None, 100, 100), None);
        // Zero speed with bytes left.
        assert_eq!(human_eta(Some(1000), 100, 0), "∞");
        assert_eq!(eta_secs(Some(1000), 100, 0), None);
        // Nothing left, even at zero speed.
        assert_eq!(human_eta(Some(1000), 1000, 0), "0s");
        // Downloaded more than total (bad server length) must not underflow.
        assert_eq!(human_eta(Some(1000), 5000, 10), "0s");
    }

    #[test]
    fn eta_formats() {
        assert_eq!(human_eta(Some(1000), 0, 1000), "1s");
        // Rounds up: 1001 bytes at 1000 B/s is 2 seconds.
        assert_eq!(human_eta(Some(1001), 0, 1000), "2s");
        assert_eq!(human_eta(Some(59), 0, 1), "59s");
        assert_eq!(human_eta(Some(185), 0, 1), "3m 05s");
        assert_eq!(human_eta(Some(3600 + 7 * 60), 0, 1), "1h 07m");
        assert_eq!(human_eta(Some(2 * 86_400 + 5 * 3600), 0, 1), "2d 5h");
    }

    #[test]
    fn eta_huge() {
        assert_eq!(human_eta(Some(u64::MAX), 0, 1), "> 99d");
        assert_eq!(human_eta(Some(u64::MAX), 0, u64::MAX), "1s");
        assert_eq!(eta_secs(Some(u64::MAX), 0, 2), Some(u64::MAX / 2 + 1));
    }

    #[test]
    fn dates() {
        assert_eq!(format_date(0, 0), "1970-01-01 00:00");
        assert_eq!(format_date(1_700_000_000, 0), "2023-11-14 22:13");
        assert_eq!(format_date(1_700_000_000, 3 * 3600), "2023-11-15 01:13");
        assert_eq!(format_date(951_782_400, 0), "2000-02-29 00:00");
        assert_eq!(format_date(-1, 0), "1969-12-31 23:59");
        assert_eq!(format_date(1_709_251_199, 0), "2024-02-29 23:59");
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 2, 29), 951_782_400 / 86_400);
        assert_eq!(days_from_civil(2024, 2, 29), 1_709_251_199 / 86_400);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
    }

    #[cfg(not(unix))]
    #[test]
    fn local_offset_is_sane() {
        for t in [0, 1_700_000_000, 1_719_792_000] {
            assert!((-14 * 3600..=14 * 3600).contains(&local_offset_at(t)));
        }
    }

    /// Single test that touches `TZ`: environment changes are not thread-safe, so no other
    /// test may depend on it.
    #[cfg(unix)]
    #[test]
    fn local_offset_follows_dst() {
        // Whatever the machine's zone is, the offset is a plausible UTC offset.
        assert!((-14 * 3600..=14 * 3600).contains(&local_offset_at(1_700_000_000)));

        // POSIX `tzset` is not exposed by every `libc` target, so declare it here.
        extern "C" {
            fn tzset();
        }

        // SAFETY: only this test changes the environment, and no other test reads TZ.
        unsafe {
            libc::setenv(c"TZ".as_ptr(), c"EST5EDT,M3.2.0,M11.1.0".as_ptr(), 1);
            tzset();
        }
        assert_eq!(local_offset_at(1_704_067_200), -5 * 3600, "2024-01-01 is standard time");
        assert_eq!(local_offset_at(1_719_792_000), -4 * 3600, "2024-07-01 is daylight time");
        assert_eq!(format_local_date(1_719_792_000), "2024-06-30 20:00");
        unsafe {
            libc::unsetenv(c"TZ".as_ptr());
            tzset();
        }
    }
}
