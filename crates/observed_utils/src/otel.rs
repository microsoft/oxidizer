// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Conversions from `observed` types to their `OpenTelemetry` counterparts.

use observed::{Severity, Text, Value};
use opentelemetry::logs::AnyValue;

/// Converts a [`Text`] into an `OTel` [`StringValue`](opentelemetry::StringValue),
/// preserving the borrowed-versus-shared distinction so neither representation
/// copies.
// Excluded from the coverage gate for the same reason as `any_value_of` below:
// the trailing arm guards the `#[non_exhaustive]` `Text` and cannot be reached.
// Unlike `any_value_of` this function delegates nothing - both real conversions
// are inline and therefore excluded too. They are pinned by the `Text::Static`
// and `Text::Shared` tests and by mutation testing, but not by the gate.
#[cfg_attr(coverage_nightly, coverage(off))]
fn string_value_of(text: Text) -> opentelemetry::StringValue {
    match text {
        Text::Static(s) => s.into(),
        Text::Shared(s) => s.into(),
        // Guards the `#[non_exhaustive]` enum; a future representation still
        // exports its contents, at the cost of a copy.
        ref other => other.as_str().to_owned().into(),
    }
}

/// Converts every element of `values` into an `OTel` list.
fn list_of<T>(values: Vec<T>, mut f: impl FnMut(T) -> AnyValue) -> AnyValue {
    AnyValue::ListAny(Box::new(values.into_iter().map(&mut f).collect()))
}

/// Converts a `u64` into an `i64`, saturating at [`i64::MAX`].
///
/// Neither `AnyValue` nor [`opentelemetry::Value`] has an unsigned variant, so a
/// `u64` must become an `i64` to be exported as a number at all. Saturating
/// keeps the value numeric and ordered, at the cost of collapsing everything
/// past `i64::MAX` onto the same reading; wrapping would instead report a large
/// count as a negative one.
fn saturating_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Converts a [`Value`] into an `OTel` [`AnyValue`], as used for log record
/// attributes and bodies.
///
/// One conversion is not variant-for-variant: a [`Value::U64`] becomes an
/// [`AnyValue::Int`], saturating at [`i64::MAX`]. `AnyValue` has no unsigned
/// variant, so the alternatives would be wrapping into a negative number or
/// changing the exported type for large values.
// The last arm guards the `#[non_exhaustive]` `Value`, so no variant that exists
// today can reach it, and coverage instrumentation counts an arm that is never
// taken as an uncovered line. The match is therefore excluded from the coverage
// gate instead of the guard being deleted: without the guard, a variant added
// upstream would either fail to compile here or silently lose data.
//
// The exclusion covers the inline arms as well, not only the guard. What stays
// measured is the work these arms delegate: `saturating_i64`, `list_of` and the
// element closures. Mutation testing still applies to everything here.
#[cfg_attr(coverage_nightly, coverage(off))]
#[must_use]
pub fn any_value_of(value: Value) -> AnyValue {
    match value {
        Value::Bool(v) => AnyValue::Boolean(v),
        Value::I64(v) => AnyValue::Int(v),
        Value::U64(v) => AnyValue::Int(saturating_i64(v)),
        Value::F64(v) => AnyValue::Double(v),
        Value::String(v) => AnyValue::String(string_value_of(v)),
        Value::BoolArray(v) => list_of(v, AnyValue::Boolean),
        Value::I64Array(v) => list_of(v, AnyValue::Int),
        Value::F64Array(v) => list_of(v, AnyValue::Double),
        Value::StringArray(v) => list_of(v, |s| AnyValue::String(string_value_of(s))),
        // Guards the `#[non_exhaustive]` enum. Unreachable for the shapes that
        // exist today; a future shape degrades to its debug form rather than
        // being dropped.
        other => AnyValue::String(format!("{other:?}").into()),
    }
}

/// Converts a [`Value`] into an `OTel` [`opentelemetry::Value`], as used for
/// metric dimensions.
///
/// As in [`any_value_of`], a [`Value::U64`] becomes an
/// [`I64`](opentelemetry::Value::I64) saturating at [`i64::MAX`]:
/// `opentelemetry::Value` has no unsigned variant either.
// Excluded from the coverage gate for the reason given above `any_value_of`.
#[cfg_attr(coverage_nightly, coverage(off))]
#[must_use]
pub fn otel_value_of(value: Value) -> opentelemetry::Value {
    use opentelemetry::Array;

    match value {
        Value::Bool(v) => opentelemetry::Value::Bool(v),
        Value::I64(v) => opentelemetry::Value::I64(v),
        Value::U64(v) => opentelemetry::Value::I64(saturating_i64(v)),
        Value::F64(v) => opentelemetry::Value::F64(v),
        Value::String(v) => opentelemetry::Value::String(string_value_of(v)),
        Value::BoolArray(v) => opentelemetry::Value::Array(Array::Bool(v)),
        Value::I64Array(v) => opentelemetry::Value::Array(Array::I64(v)),
        Value::F64Array(v) => opentelemetry::Value::Array(Array::F64(v)),
        Value::StringArray(v) => opentelemetry::Value::Array(Array::String(v.into_iter().map(string_value_of).collect())),
        // Guards the `#[non_exhaustive]` enum; see `any_value_of`.
        other => opentelemetry::Value::String(format!("{other:?}").into()),
    }
}

/// Converts a [`Severity`] into its `OTel` counterpart.
#[must_use]
pub fn otel_severity_of(severity: Severity) -> opentelemetry::logs::Severity {
    use opentelemetry::logs::Severity as Otel;

    match severity {
        Severity::Trace => Otel::Trace,
        Severity::Debug => Otel::Debug,
        Severity::Warn => Otel::Warn,
        Severity::Error => Otel::Error,
        Severity::Fatal => Otel::Fatal,
        // `Severity::Info`, plus the guard for the `#[non_exhaustive]` enum. A
        // severity this crate does not know about maps to `Info` rather than to
        // an extreme: alerting keys off `severity_number`, so defaulting to
        // `Fatal` would page on an unknown variant and `Trace` would hide it.
        _ => Otel::Info,
    }
}
