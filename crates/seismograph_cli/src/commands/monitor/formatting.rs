// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared formatting for monitor models, reports, and terminal views.

use jiff::fmt::friendly::{FractionalUnit, Spacing, SpanPrinter};
use jiff::{SignedDuration, SignedDurationRound, Unit};

// #[gamma::skip(all, reason = "This private formatter implements digit grouping and capacity sizing; exhaustive mutation assertions would mirror arithmetic details")]
pub(super) fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(digit);
    }
    formatted
}

// #[gamma::skip(all, reason = "This private formatter selects binary units and decimal presentation; boundary tests cover user-visible output")]
pub(super) fn format_bytes(bytes: u64) -> String {
    const KIBIBYTE: u64 = 1024;
    const MEBIBYTE: u64 = KIBIBYTE * 1024;
    const GIBIBYTE: u64 = MEBIBYTE * 1024;
    if bytes >= GIBIBYTE {
        format_decimal(bytes, GIBIBYTE, "GiB", true)
    } else if bytes >= MEBIBYTE {
        format_decimal(bytes, MEBIBYTE, "MiB", true)
    } else if bytes >= KIBIBYTE {
        format_decimal(bytes, KIBIBYTE, "KiB", true)
    } else {
        format!("{bytes} B")
    }
}

pub(super) fn format_runtime_duration(nanos: u64) -> String {
    format_duration(nanos, Spacing::None, Some(2))
}

// #[gamma::skip(all, reason = "This private formatter delegates prose spacing and precision to Jiff; analysis tests cover user-visible evidence")]
pub(super) fn format_prose_duration(nanos: u64) -> String {
    format_duration(nanos, Spacing::BetweenUnits, Some(2))
}

// #[gamma::skip(all, reason = "This private formatter searches precision levels for collision-free histogram labels; focused tests cover readable output")]
pub(super) fn format_histogram_durations(nanos: &[u64]) -> Vec<String> {
    for precision in 0..=9 {
        let labels = nanos
            .iter()
            .map(|nanos| format_duration(*nanos, Spacing::None, Some(precision)))
            .collect::<Vec<_>>();
        if labels.windows(2).all(|pair| pair[0] != pair[1]) {
            return labels;
        }
    }
    nanos.iter().map(|nanos| format_duration(*nanos, Spacing::None, Some(9))).collect()
}

fn format_duration(nanos: u64, spacing: Spacing, precision: Option<u8>) -> String {
    let mut duration = SignedDuration::from_nanos_i128(i128::from(nanos));
    if precision == Some(2) {
        let smallest = match nanos {
            0..1_000 => None,
            1_000..1_000_000 => Some(Unit::Nanosecond),
            1_000_000..1_000_000_000 => Some(Unit::Microsecond),
            _ => Some(Unit::Millisecond),
        };
        if let Some(smallest) = smallest {
            duration = duration
                .round(SignedDurationRound::new().smallest(smallest).increment(10))
                .expect("fixed decimal-duration rounding units and increment are valid");
        }
    }
    let rounded_nanos = duration.as_nanos();
    let (fractional, zero_unit) = match rounded_nanos {
        0..1_000 => (None, Unit::Nanosecond),
        1_000..1_000_000 => (Some(FractionalUnit::Microsecond), Unit::Microsecond),
        1_000_000..1_000_000_000 => (Some(FractionalUnit::Millisecond), Unit::Millisecond),
        _ => (Some(FractionalUnit::Second), Unit::Second),
    };
    SpanPrinter::new()
        .spacing(spacing)
        .fractional(fractional)
        .zero_unit(zero_unit)
        .precision(precision)
        .duration_to_string(&duration)
}

// #[gamma::skip(all, reason = "This private decimal helper controls fixed-width text and suffix spacing; public monitor tests cover rendered values")]
fn format_decimal(value: u64, unit: u64, suffix: &str, space: bool) -> String {
    let whole = value / unit;
    let hundredths = value % unit * 100 / unit;
    let separator = if space { " " } else { "" };
    format!("{whole}.{hundredths:02}{separator}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_labels_increase_precision_to_avoid_collisions() {
        let labels = format_histogram_durations(&[120_000, 670_000, 1_100_000, 1_600_000, 2_000_000]);

        assert!(labels.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(&labels[2..], ["1.1ms", "1.6ms", "2.0ms"]);
    }

    #[test]
    fn histogram_labels_keep_units_at_nanosecond_precision() {
        let labels = format_histogram_durations(&[1_000_000, 1_000_001]);

        assert!(labels.windows(2).all(|pair| pair[0] != pair[1]));
        assert!(labels.iter().all(|label| label.ends_with("ms")));
    }

    #[test]
    fn histogram_labels_keep_close_second_values_readable() {
        assert_eq!(
            format_histogram_durations(&[
                1_250_560_000,
                1_250_612_966,
                1_250_665_933,
                1_250_718_900,
                1_250_771_867,
                1_250_824_833,
            ]),
            ["1.25056s", "1.25061s", "1.25066s", "1.25071s", "1.25077s", "1.25082s"]
        );
    }

    #[test]
    fn byte_units_change_at_exact_binary_boundaries() {
        assert_eq!(
            [
                format_bytes(1_023),
                format_bytes(1_024),
                format_bytes(1_048_575),
                format_bytes(1_048_576),
                format_bytes(1_073_741_823),
                format_bytes(1_073_741_824),
            ],
            ["1023 B", "1.00 KiB", "1023.99 KiB", "1.00 MiB", "1023.99 MiB", "1.00 GiB"]
        );
    }

    #[test]
    fn counts_use_three_digit_groups() {
        assert_eq!(
            [format_count(0), format_count(999), format_count(1_000), format_count(1_000_000)],
            ["0", "999", "1,000", "1,000,000"]
        );
    }

    #[test]
    fn histogram_labels_use_nanosecond_precision_when_required() {
        assert_eq!(
            format_histogram_durations(&[1_000_000_000, 1_000_000_001]),
            ["1.000000000s", "1.000000001s"]
        );
    }

    #[test]
    fn saturated_duration_remains_formatable_after_rounding() {
        assert!(!format_runtime_duration(u64::MAX).is_empty());
    }
}
