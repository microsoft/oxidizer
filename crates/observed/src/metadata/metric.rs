// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Metric signal metadata.

/// Metric instrument kind for per-field metric routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InstrumentKind {
    /// A monotonically increasing sum (only non-negative increments).
    Counter,
    /// A sum that can go up or down.
    UpDownCounter,
    /// A point-in-time value.
    Gauge,
    /// A distribution of measured values.
    Histogram,
}

impl std::fmt::Display for InstrumentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Counter => write!(f, "Counter"),
            Self::UpDownCounter => write!(f, "UpDownCounter"),
            Self::Gauge => write!(f, "Gauge"),
            Self::Histogram => write!(f, "Histogram"),
        }
    }
}

/// Numeric representation of a metric measurement after widening without loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MetricValueKind {
    /// Unsigned integer measurements, widened to `u64`.
    U64,
    /// Signed integer measurements, widened to `i64`.
    I64,
    /// Floating-point measurements, widened to `f64`.
    F64,
}

/// Describes a metric instrument derived from event metadata.
///
/// Two kinds of metric descriptions exist:
/// - **Field-level**: embedded in [`FieldDescriptor::metric`](crate::metadata::FieldDescriptor::metric).
///   The field's value is the measurement recorded for this instrument.
/// - **Event-level**: returned by [`EventDescription::metric`](crate::metadata::EventDescription::metric).
///   Records `1.0` per emission (count semantics, no associated field value).
#[derive(Debug, Clone, Copy)]
pub struct MetricDescription {
    /// The `OTel` instrument name (e.g. `"http.server.request.duration"`).
    instrument_name: &'static str,
    /// The instrument kind.
    kind: InstrumentKind,
    /// Human-readable description of what the instrument measures. Empty if unset.
    description: &'static str,
    /// Unit of measurement (e.g. `"ms"`, `"By"`, `"{request}"`). Empty if unset.
    ///
    /// Should follow [UCUM] when describing physical units.
    ///
    /// [UCUM]: https://ucum.org/ucum
    unit: &'static str,
    value_kind: MetricValueKind,
    /// Bucket boundaries of a histogram. `None` if unset.
    boundaries: Option<&'static [f64]>,
}

impl MetricDescription {
    #[must_use]
    pub(crate) const fn new(
        instrument_name: &'static str,
        kind: InstrumentKind,
        description: &'static str,
        unit: &'static str,
        value_kind: MetricValueKind,
    ) -> Self {
        Self {
            instrument_name,
            kind,
            description,
            unit,
            value_kind,
            boundaries: None,
        }
    }

    /// Numeric representation of the instrument's measurement.
    ///
    /// The event macro derives this from the field type. Fieldless counters
    /// use [`MetricValueKind::U64`] and record one per emission.
    #[must_use]
    pub const fn value_kind(&self) -> MetricValueKind {
        self.value_kind
    }

    /// Sets the bucket boundaries of a histogram. An empty list asks for a histogram without buckets.
    ///
    /// An exporter that creates an OpenTelemetry histogram for the instrument passes the
    /// boundaries to it.
    ///
    /// # Panics
    ///
    /// Panics if a boundary is not finite or not greater than the boundary before it, which
    /// OpenTelemetry requires. In a `const`, such as the one that `#[event]` generates, the build
    /// fails instead.
    #[must_use]
    pub(crate) const fn with_boundaries(mut self, boundaries: &'static [f64]) -> Self {
        check_boundaries(boundaries);
        self.boundaries = Some(boundaries);
        self
    }

    /// Returns the `OTel` instrument name.
    #[must_use]
    pub const fn instrument_name(&self) -> &'static str {
        self.instrument_name
    }

    /// Returns the instrument kind.
    #[must_use]
    pub const fn kind(&self) -> InstrumentKind {
        self.kind
    }

    /// Returns the instrument description, or `""` if unset.
    #[must_use]
    pub const fn description(&self) -> &'static str {
        self.description
    }

    /// Returns the instrument unit, or `""` if unset.
    #[must_use]
    pub const fn unit(&self) -> &'static str {
        self.unit
    }

    /// Returns the bucket boundaries of a histogram, or `None` if unset.
    #[must_use]
    pub const fn boundaries(&self) -> Option<&'static [f64]> {
        self.boundaries
    }
}

/// Panics unless each boundary is finite and greater than the boundary before it.
const fn check_boundaries(boundaries: &[f64]) {
    if let [boundary, rest @ ..] = boundaries {
        assert!(boundary.is_finite(), "a histogram boundary must be finite");
        if let [next, ..] = rest {
            assert!(*boundary < *next, "histogram boundaries must be in strictly increasing order");
        }
        check_boundaries(rest);
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::panic::{RefUnwindSafe, UnwindSafe};

    use super::*;

    static_assertions::assert_impl_all!(MetricValueKind: UnwindSafe, RefUnwindSafe);
    static_assertions::assert_impl_all!(MetricDescription: UnwindSafe, RefUnwindSafe);

    #[test]
    fn runtime_description_preserves_the_selected_numeric_representation() {
        for kind in [MetricValueKind::U64, MetricValueKind::I64, MetricValueKind::F64] {
            let metric = MetricDescription::new("value", InstrumentKind::Gauge, "", "", kind);
            assert_eq!(metric.value_kind(), kind);
        }
    }

    #[test]
    fn metadata_preserves_numeric_representation_and_explicit_text() {
        let defaults = MetricDescription::new("count", InstrumentKind::Counter, "", "", MetricValueKind::U64);
        assert_eq!(
            (
                defaults.instrument_name(),
                defaults.kind(),
                defaults.description(),
                defaults.unit(),
                defaults.value_kind()
            ),
            ("count", InstrumentKind::Counter, "", "", MetricValueKind::U64),
        );
        let explicit = MetricDescription::new("size", InstrumentKind::Histogram, "size", "By", MetricValueKind::F64);
        assert_eq!(
            (
                explicit.instrument_name(),
                explicit.kind(),
                explicit.description(),
                explicit.unit(),
                explicit.value_kind()
            ),
            ("size", InstrumentKind::Histogram, "size", "By", MetricValueKind::F64),
        );
    }

    #[test]
    fn instrument_kind_display_is_nonempty_and_unique() {
        use std::collections::HashSet;

        let variants = [
            InstrumentKind::Counter,
            InstrumentKind::UpDownCounter,
            InstrumentKind::Gauge,
            InstrumentKind::Histogram,
        ];
        let mut seen = HashSet::new();
        for kind in variants {
            let rendered = kind.to_string();
            assert!(!rendered.is_empty(), "{kind:?} renders an empty string");
            assert!(seen.insert(rendered.clone()), "duplicate Display output {rendered:?} for {kind:?}");
        }
    }

    #[test]
    fn metric_description_reports_description_and_unit_verbatim() {
        // Both reach the exported instrument as-is, and they must not be
        // transposed with one another or with the instrument name.
        let desc = MetricDescription::new(
            "http.server.duration",
            InstrumentKind::Histogram,
            "server duration",
            "ms",
            MetricValueKind::F64,
        );

        assert_eq!(desc.description(), "server duration");
        assert_eq!(desc.unit(), "ms");
    }

    #[test]
    fn metric_description_keeps_the_boundaries_it_is_given() {
        let plain = MetricDescription::new("http.server.duration", InstrumentKind::Histogram, "", "s", MetricValueKind::F64);
        let without_buckets = crate::__private::with_boundaries(std::hint::black_box(plain), &[]);
        let bucketed = crate::__private::with_boundaries(std::hint::black_box(plain), &[0.5, 1.0]);

        assert_eq!(
            (plain.boundaries(), without_buckets.boundaries(), bucketed.boundaries()),
            (None, Some(&[][..]), Some(&[0.5, 1.0][..]))
        );
    }

    #[test]
    #[should_panic(expected = "a histogram boundary must be finite")]
    fn boundary_that_is_not_finite_panics() {
        let _ = MetricDescription::new("http.server.duration", InstrumentKind::Histogram, "", "s", MetricValueKind::F64)
            .with_boundaries(&[0.5, f64::INFINITY]);
    }

    #[test]
    #[should_panic(expected = "histogram boundaries must be in strictly increasing order")]
    fn repeated_boundary_panics() {
        let _ = MetricDescription::new("http.server.duration", InstrumentKind::Histogram, "", "s", MetricValueKind::F64)
            .with_boundaries(&[0.5, 1.0, 1.0]);
    }
}
