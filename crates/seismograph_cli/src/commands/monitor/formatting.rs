// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared formatting for monitor models, reports, and terminal views.

use jiff::fmt::friendly::{FractionalUnit, Spacing, SpanPrinter};
use jiff::{SignedDuration, SignedDurationRound, Unit};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use seismograph_model::Label;
use seismograph_model::operations::{Family, Operation};

pub(super) const LOCATION_UNAVAILABLE: &str = "not captured";

pub(super) fn format_location(location: Option<&(impl std::fmt::Display + ?Sized)>) -> String {
    location.map_or_else(|| LOCATION_UNAVAILABLE.to_owned(), ToString::to_string)
}

pub(super) fn format_location_tail(location: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if Line::from(location).width() <= limit {
        return location.to_owned();
    }
    let ellipsis = "…";
    let budget = limit.saturating_sub(Line::from(ellipsis).width());
    let span = Span::raw(location);
    let graphemes: Vec<&str> = span.styled_graphemes(Style::default()).map(|grapheme| grapheme.symbol).collect();
    let mut used = 0;
    let mut start = graphemes.len();
    for (index, symbol) in graphemes.iter().enumerate().rev() {
        let width = Line::from(*symbol).width();
        if used + width > budget {
            break;
        }
        used += width;
        start = index;
    }
    let mut result = String::from(ellipsis);
    for symbol in &graphemes[start..] {
        result.push_str(symbol);
    }
    result
}

pub(super) fn operation_label(operation: Operation) -> &'static str {
    operation
        .event_kind()
        .label()
        .expect("every supported operation has an event-kind catalog label")
}

pub(super) const fn family_label(family: Family) -> &'static str {
    family.label()
}

pub(super) const fn primitive_operation_label(operation: Operation) -> &'static str {
    operation.label()
}

pub(super) const fn identity_note(family: Family) -> &'static str {
    match family {
        Family::Allocation => {
            "Retained allocation lifetimes include resizes. Gaps can hide endpoints. The freeing actor is not the allocation owner."
        }
        Family::Arc => "Arc address observations split at retained create/drop boundaries; missing lifetimes can hide address reuse",
        Family::UnknownLock => "Lock address observations; lock family and object lifetime are not recorded",
        _ => "Same-family address observations, not a guaranteed single object lifetime; address reuse can be present",
    }
}

pub(super) fn format_count(value: u64) -> String {
    let digits = value.to_string();
    // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, literal.int_to_one, tag = "equivalent", reason = "The initial capacity does not affect the formatted count; String grows if it needs more space.")]
    let mut formatted = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(digit);
    }
    formatted
}

pub(super) fn format_bytes(bytes: u64) -> String {
    const KIBIBYTE: u64 = 1024;
    const MEBIBYTE: u64 = KIBIBYTE * 1024;
    const GIBIBYTE: u64 = MEBIBYTE * 1024;
    if bytes >= GIBIBYTE {
        format_decimal(bytes, GIBIBYTE, "GiB")
    } else if bytes >= MEBIBYTE {
        format_decimal(bytes, MEBIBYTE, "MiB")
    } else if bytes >= KIBIBYTE {
        format_decimal(bytes, KIBIBYTE, "KiB")
    } else {
        format!("{bytes} B")
    }
}

pub(super) fn format_runtime_duration(nanos: u64) -> String {
    format_duration(nanos, Spacing::None, Some(2))
}

pub(super) fn format_histogram_durations(nanos: &[u64]) -> Vec<String> {
    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Jiff clamps precision to nine, so passing ten produces the same labels.")]
    let max_precision = 9;
    // #[gamma::skip(range.exclusive_to_inclusive, tag = "equivalent", reason = "The additional precisions print the same labels as the fallback.")]
    for precision in 0..max_precision {
        let labels = nanos
            .iter()
            .map(|nanos| format_duration(*nanos, Spacing::None, Some(precision)))
            .collect::<Vec<_>>();
        if labels.windows(2).all(|pair| pair[0] != pair[1]) {
            return labels;
        }
    }
    nanos
        .iter()
        .map(|nanos| format_duration(*nanos, Spacing::None, Some(max_precision)))
        .collect()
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

fn format_decimal(value: u64, unit: u64, suffix: &str) -> String {
    let whole = value / unit;
    let hundredths = value % unit * 100 / unit;
    format!("{whole}.{hundredths:02} {suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_separators_never_precede_the_first_digit() {
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(123_456), "123,456");
    }

    #[test]
    fn bytes_use_the_largest_whole_binary_unit_and_truncate_hundredths() {
        for (bytes, expected) in [
            (1_023, "1023 B"),
            (1_024, "1.00 KiB"),
            (1_535, "1.49 KiB"),
            (1_048_575, "1023.99 KiB"),
            (1_048_576, "1.00 MiB"),
            (1_073_741_823, "1023.99 MiB"),
            (1_073_741_824, "1.00 GiB"),
            (2_147_483_647, "1.99 GiB"),
        ] {
            assert_eq!(format_bytes(bytes), expected);
        }
    }

    #[test]
    fn histogram_labels_increase_precision_and_preserve_units() {
        let labels = format_histogram_durations(&[120_000, 670_000, 1_100_000, 1_600_000, 2_000_000]);

        assert!(labels.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(&labels[2..], ["1.1ms", "1.6ms", "2.0ms"]);
        let labels = format_histogram_durations(&[1_000_000, 1_000_001]);

        assert!(labels.windows(2).all(|pair| pair[0] != pair[1]));
        assert!(labels.iter().all(|label| label.ends_with("ms")));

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
    fn histogram_labels_preserve_nanoseconds_for_close_or_duplicate_bounds() {
        assert_eq!(format_histogram_durations(&[1_000_000_000, 2_000_000_000]), ["1s", "2s"]);
        assert_eq!(
            format_histogram_durations(&[1_000_000_010, 1_000_000_011]),
            ["1.000000010s", "1.000000011s"]
        );
        assert_eq!(
            format_histogram_durations(&[1_000_000_010, 1_000_000_020]),
            ["1.00000001s", "1.00000002s"]
        );
        assert_eq!(
            format_histogram_durations(&[1_000_000_010, 1_000_000_010]),
            ["1.000000010s", "1.000000010s"]
        );
    }

    #[test]
    fn saturated_duration_remains_formatable_after_rounding() {
        assert!(!format_runtime_duration(u64::MAX).is_empty());
    }

    #[test]
    fn operation_presentation_covers_the_model_catalog() {
        for operation in Operation::ALL {
            assert!(!operation_label(operation).is_empty());
            assert!(!primitive_operation_label(operation).is_empty());
            assert!(!family_label(operation.family()).is_empty());
            assert!(!identity_note(operation.family()).is_empty());
        }
    }

    #[test]
    fn location_tail_preserves_filename_line_and_column() {
        let path = "crates/my_service/src/handlers/orders/checkout.rs:142:9";
        assert_eq!(format_location_tail(path, 0), "");
        assert_eq!(format_location_tail(path, 1), "…");
        assert_eq!(format_location_tail(path, 20), "…s/checkout.rs:142:9");
        assert_eq!(format_location_tail(path, 55), path);
        assert_eq!(format_location_tail("src/lib.rs:4:1", 20), "src/lib.rs:4:1");

        let wide = "src/处理.rs:42:9";
        let truncated_10 = format_location_tail(wide, 10);
        assert_eq!(truncated_10, "….rs:42:9");
        assert!(Line::from(truncated_10.as_str()).width() <= 10);

        let truncated_11 = format_location_tail(wide, 11);
        assert_eq!(truncated_11, "…理.rs:42:9");
        assert_eq!(Line::from(truncated_11.as_str()).width(), 11);

        let combining = "crates/demo/src/cafe\u{0301}.rs:4:1";
        let truncated_combining = format_location_tail(combining, 14);
        assert_eq!(truncated_combining, "…c/cafe\u{0301}.rs:4:1");
        assert_eq!(Line::from(truncated_combining.as_str()).width(), 14);
    }
}
