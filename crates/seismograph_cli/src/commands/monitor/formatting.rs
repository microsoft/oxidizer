// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared formatting for monitor models, reports, and terminal views.

use jiff::fmt::friendly::{FractionalUnit, Spacing, SpanPrinter};
use jiff::{SignedDuration, SignedDurationRound, Unit};
use seismograph_model::EnumExt;
use seismograph_model::operations::{Family, Operation};

pub(super) fn operation_label(operation: Operation) -> &'static str {
    operation
        .event_kind()
        .caption()
        .expect("every supported operation has an event-kind catalog caption")
}

pub(super) const fn family_label(family: Family) -> &'static str {
    match family {
        Family::Allocation => "Allocation",
        Family::Arc => "Arc",
        Family::Mutex => "Mutex",
        Family::RwLock => "RwLock",
        Family::Barrier => "Barrier",
        Family::Condvar => "Condvar",
        Family::Notify => "Notify",
        Family::Once => "OnceLock / LazyLock",
        Family::Channel => "Channel",
        Family::UnknownLock => "Mutex or RwLock",
    }
}

pub(super) const fn primitive_operation_label(operation: Operation) -> &'static str {
    match operation {
        Operation::Allocation => "Allocation",
        Operation::Reallocation => "Allocation resize",
        Operation::Deallocation => "Deallocation",
        Operation::ArcCreate => "Create",
        Operation::ArcClone => "Clone",
        Operation::ArcDeref => "Deref",
        Operation::ArcDrop => "Final drop",
        Operation::ArcRelocate => "Relocate",
        Operation::MutexAccess => "Acquisition",
        Operation::MutexContention => "Contention",
        Operation::MutexRelease => "Release",
        Operation::RwLockReadAccess => "Read acquisition",
        Operation::RwLockReadContention => "Read contention",
        Operation::RwLockReadRelease => "Read release",
        Operation::RwLockWriteAccess => "Write acquisition",
        Operation::RwLockWriteContention => "Write contention",
        Operation::RwLockWriteRelease => "Write release",
        Operation::BarrierAccess => "Completed wait",
        Operation::BarrierContention => "Blocked wait",
        Operation::BarrierRelease => "Generation release",
        Operation::CondvarAccess => "Completed wait",
        Operation::CondvarContention => "Blocked wait",
        Operation::CondvarNotify => "Notification",
        Operation::NotifyAccess => "Completed wait",
        Operation::NotifyContention => "No immediate permit",
        Operation::NotifySignal => "Notification",
        Operation::OnceAccess => "Access",
        Operation::OnceContention => "Contention",
        Operation::OnceInitialize => "Initialization",
        Operation::ChannelSend => "Send",
        Operation::ChannelSendContention => "Send contention",
        Operation::ChannelReceive => "Receive",
        Operation::ChannelReceiveContention => "Receive wait (empty)",
        Operation::ChannelClose => "Close",
        Operation::ChannelHighWatermark => "High watermark",
        Operation::LockPoisoned => "Poisoned",
        Operation::LockPoisonObserved => "Poison observed",
        Operation::LockPoisonCleared => "Poison cleared",
    }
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
}
