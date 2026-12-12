//! Byte size, speed, and ETA formatting consistent with Baixar's unit rules.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ByteUnitSystem {
    #[default]
    Decimal,
    Binary,
}

const DECIMAL_UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB", "EB"];
const BINARY_UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];

fn write_byte_parts(out: &mut String, bytes: u64, unit_system: ByteUnitSystem, decimals: u32) -> &'static str {
    let units = match unit_system {
        ByteUnitSystem::Decimal => DECIMAL_UNITS,
        ByteUnitSystem::Binary => BINARY_UNITS,
    };
    let base: u128 = match unit_system {
        ByteUnitSystem::Decimal => 1000,
        ByteUnitSystem::Binary => 1024,
    };
    let value = u128::from(bytes);
    let mut unit_index = 0usize;
    let mut unit_size: u128 = 1;
    while unit_index < units.len() - 1 && value >= unit_size * base {
        unit_index += 1;
        unit_size *= base;
    }
    if unit_index == 0 {
        let _ = write!(out, "{value}");
        return "B";
    }

    let scale = 10u128.pow(decimals);
    let mut rounded = (value * scale + unit_size / 2) / unit_size;
    if rounded >= base * scale && unit_index < units.len() - 1 {
        unit_index += 1;
        unit_size *= base;
        rounded = (value * scale + unit_size / 2) / unit_size;
    }

    if decimals == 0 {
        let _ = write!(out, "{rounded}");
    } else {
        let whole = rounded / scale;
        let frac = rounded % scale;
        let _ = write!(out, "{whole}.{frac:0width$}", width = decimals as usize);
    }
    units[unit_index]
}

pub fn format_byte_parts(bytes: u64, unit_system: ByteUnitSystem, decimals: u32) -> (String, &'static str) {
    let mut number = String::with_capacity(12);
    let unit = write_byte_parts(&mut number, bytes, unit_system, decimals);
    (number, unit)
}

pub fn format_bytes(bytes: u64, unit_system: ByteUnitSystem) -> String {
    let mut out = String::with_capacity(16);
    let unit = write_byte_parts(&mut out, bytes, unit_system, 2);
    out.push(' ');
    out.push_str(unit);
    out
}

pub fn format_speed(bytes_per_sec: u64, unit_system: ByteUnitSystem) -> String {
    let mut out = String::with_capacity(18);
    let unit = write_byte_parts(&mut out, bytes_per_sec, unit_system, 1);
    out.push(' ');
    out.push_str(unit);
    out.push_str("/s");
    out
}

pub fn format_speed_limit(bytes_per_sec: u64, unit_system: ByteUnitSystem) -> String {
    if bytes_per_sec == 0 {
        return "∞".to_string();
    }
    let mut out = String::with_capacity(18);
    let unit = write_byte_parts(&mut out, bytes_per_sec, unit_system, 1);
    if out.ends_with(".0") {
        out.truncate(out.len() - 2);
    }
    out.push(' ');
    out.push_str(unit);
    out.push_str("/s");
    out
}

/// Compact speed text for macOS menu bar speedometer (minimum unit KB/s or KiB/s).
pub fn format_tray_speed(bytes_per_sec: u64, unit_system: ByteUnitSystem) -> String {
    let base = match unit_system {
        ByteUnitSystem::Decimal => 1000.0_f64,
        ByteUnitSystem::Binary => 1024.0_f64,
    };
    let units = match unit_system {
        ByteUnitSystem::Decimal => ["KB/s", "MB/s", "GB/s", "TB/s"],
        ByteUnitSystem::Binary => ["KiB/s", "MiB/s", "GiB/s", "TiB/s"],
    };
    if bytes_per_sec == 0 {
        return format!("0 {}", units[0]);
    }
    let mut val = (bytes_per_sec as f64) / base;
    let mut idx = 0usize;
    while val >= base && idx + 1 < units.len() {
        val /= base;
        idx += 1;
    }
    if val >= 100.0 {
        format!("{val:.0} {}", units[idx])
    } else if val >= 10.0 {
        format!("{val:.1} {}", units[idx])
    } else {
        format!("{val:.2} {}", units[idx])
    }
}

pub fn format_eta(seconds: u64) -> String {
    if seconds == 0 {
        return "--".to_string();
    }
    if seconds >= 86_400 * 99 {
        return ">99d".to_string();
    }
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3600;
    let mins = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if days > 0 {
        format!("{days}d {hours:02}h")
    } else if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_decimal_and_binary_bytes() {
        assert_eq!(format_bytes(0, ByteUnitSystem::Decimal), "0 B");
        assert_eq!(format_bytes(1500, ByteUnitSystem::Decimal), "1.50 KB");
        assert_eq!(format_bytes(1536, ByteUnitSystem::Binary), "1.50 KiB");
        assert_eq!(format_speed(2_500_000, ByteUnitSystem::Decimal), "2.5 MB/s");
        assert_eq!(format_speed_limit(512 * 1024, ByteUnitSystem::Binary), "512 KiB/s");
    }

    #[test]
    fn formats_eta_cleanly() {
        assert_eq!(format_eta(0), "--");
        assert_eq!(format_eta(65), "01:05");
        assert_eq!(format_eta(3661), "01:01:01");
        assert_eq!(format_eta(90_000), "1d 01h");
    }
}
