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

/// Current local UTC offset in seconds (0 when it cannot be determined).
#[cfg(windows)]
pub fn local_offset_secs() -> i64 {
    #[repr(C)]
    struct Tzi {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: [u16; 8],
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: [u16; 8],
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTimeZoneInformation(tzi: *mut Tzi) -> u32;
    }
    // SAFETY: `Tzi` mirrors TIME_ZONE_INFORMATION (172 bytes, plain integers) and the
    // call only writes into the struct we pass.
    let (result, tzi) = unsafe {
        let mut tzi: Tzi = std::mem::zeroed();
        let result = GetTimeZoneInformation(&mut tzi);
        (result, tzi)
    };
    let bias_minutes = match result {
        0 => tzi.bias,
        1 => tzi.bias + tzi.standard_bias,
        2 => tzi.bias + tzi.daylight_bias,
        _ => return 0,
    };
    -i64::from(bias_minutes) * 60
}

#[cfg(not(windows))]
pub fn local_offset_secs() -> i64 {
    0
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
    fn local_offset_is_sane() {
        let off = local_offset_secs();
        assert!((-14 * 3600..=14 * 3600).contains(&off));
    }
}
