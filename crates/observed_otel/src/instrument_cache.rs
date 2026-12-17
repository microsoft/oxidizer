// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thread-local metric instrument cache used by [`MetricEventProcessor`](crate::MetricEventProcessor).
//!
//! Instruments are created lazily on first use per thread and cached for
//! subsequent recordings. Uses thread-local storage so the hot path is lock-free.

use std::any::type_name;
use std::borrow::Cow;
use std::cell::RefCell;

use observed::metadata::{InstrumentKind, MetricDescription};
use opentelemetry::metrics::Meter;
use opentelemetry_sdk::metrics::InstrumentKind as OtelInstrumentKind;
use rustc_hash::FxHashMap;
use thread_local::ThreadLocal;

/// A cached `OTel` metric instrument.
///
/// Cloning shares the underlying `OTel` instrument.
#[derive(Clone)]
enum Instrument {
    // TODO: we need to support all numeric types
    Histogram(opentelemetry::metrics::Histogram<f64>),
    Gauge(opentelemetry::metrics::Gauge<f64>),
    UpDownCounter(opentelemetry::metrics::UpDownCounter<f64>),
    Counter(opentelemetry::metrics::Counter<f64>),
}

impl Instrument {
    fn record(&self, value: f64, attributes: &[opentelemetry::KeyValue]) {
        match self {
            Self::Histogram(h) => h.record(value, attributes),
            Self::Gauge(g) => g.record(value, attributes),
            Self::UpDownCounter(c) => c.add(value, attributes),
            Self::Counter(c) => c.add(value, attributes),
        }
    }
}

/// The identifying properties of an instrument.
///
/// Copied from `opentelemetry_sdk` 0.31.0 (`metrics::instrument::InstrumentId`),
/// which is not exported from the crate. The SDK lowercases the name before it
/// compares two keys, because instrument names are case-insensitive. This key
/// keeps the name as declared, so that a lookup does not allocate. Names that
/// differ only in case get separate cache entries, and the SDK records both
/// into the instrument that it created first.
///
/// Source: <https://github.com/open-telemetry/opentelemetry-rust/blob/v0.31.0/opentelemetry-sdk/src/metrics/instrument.rs#L331-L358>
#[derive(Debug, PartialEq, Eq, Hash)]
struct InstrumentId {
    /// The human-readable identifier of the instrument.
    name: Cow<'static, str>,
    /// Describes the purpose of the data.
    description: Cow<'static, str>,
    /// Defines the functional group of the instrument.
    kind: OtelInstrumentKind,
    /// The unit of measurement recorded.
    unit: Cow<'static, str>,
    /// Number is the underlying data type of the instrument.
    number: Cow<'static, str>,
}

impl InstrumentId {
    /// Builds an `InstrumentId` from a `MetricDescription`.
    /// `number` is hardcoded to `"f64"` because [`Instrument`] only
    /// builds `f64` instruments.
    fn from_metric(metric: &MetricDescription) -> Self {
        let kind = match metric.kind() {
            InstrumentKind::Histogram => OtelInstrumentKind::Histogram,
            InstrumentKind::Gauge => OtelInstrumentKind::Gauge,
            InstrumentKind::UpDownCounter => OtelInstrumentKind::UpDownCounter,
            // `InstrumentKind` is `#[non_exhaustive]`; `Counter` and any
            // future variant both fall back to `Counter`.
            InstrumentKind::Counter | _ => OtelInstrumentKind::Counter,
        };
        Self {
            name: Cow::Borrowed(metric.instrument_name()),
            description: Cow::Borrowed(metric.description()),
            kind,
            unit: Cow::Borrowed(metric.unit()),
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "equivalent", reason = "Instrument only builds f64 instruments, so every key carries the same number and it never distinguishes cache entries.")]
            number: Cow::Borrowed("f64"),
        }
    }
}

/// Identifies a [`MetricDescription`] by the addresses and lengths of its
/// static strings and by its kind.
///
/// Static strings never move, so equal addresses and lengths mean equal text.
/// Hashing and comparing these few words is cheaper than hashing and comparing
/// the text, which [`InstrumentId`] does. Equal text at another address gets
/// its own key, but it resolves to the same instrument through
/// [`InstrumentId`].
#[derive(Debug, PartialEq, Eq, Hash)]
struct DescriptionAddress {
    name: (usize, usize),
    description: (usize, usize),
    unit: (usize, usize),
    kind: InstrumentKind,
}

impl DescriptionAddress {
    fn of(metric: &MetricDescription) -> Self {
        Self {
            name: address(metric.instrument_name()),
            description: address(metric.description()),
            unit: address(metric.unit()),
            kind: metric.kind(),
        }
    }
}

/// Returns the address and the length of `text`.
fn address(text: &'static str) -> (usize, usize) {
    (text.as_ptr().addr(), text.len())
}

/// The instruments that one thread found, by description address and by
/// [`InstrumentId`].
#[derive(Default)]
struct Instruments {
    by_address: FxHashMap<DescriptionAddress, Instrument>,
    by_id: FxHashMap<InstrumentId, Instrument>,
}

/// Thread-local cache of `OTel` metric instruments.
///
/// Each thread keeps its own instruments, so the hot path takes no locks and
/// no atomics. A recording first looks up the instrument by the addresses of
/// the description's strings. On a miss, it looks up or creates the instrument
/// by [`InstrumentId`], so equal descriptions at different addresses share one
/// instrument, and remembers it by address. Descriptions are compile-time
/// constants, so both maps stay small.
pub(crate) struct InstrumentCache {
    meter: Meter,
    cache: ThreadLocal<RefCell<Instruments>>,
}

impl InstrumentCache {
    /// Creates a new empty instrument slot backed by the given meter.
    pub(crate) fn new(meter: Meter) -> Self {
        Self {
            meter,
            cache: ThreadLocal::new(),
        }
    }

    /// Resolves the instrument for the given metric description (creating and
    /// caching it on first use per thread), then records the data point.
    pub(crate) fn record(&self, metric: &MetricDescription, value: f64, attributes: &[opentelemetry::KeyValue]) {
        let cell = self.cache.get_or(|| RefCell::new(Instruments::default()));
        let mut cache = cell.borrow_mut();

        let address = DescriptionAddress::of(metric);
        if let Some(instrument) = cache.by_address.get(&address) {
            instrument.record(value, attributes);
            return;
        }

        let instrument = cache
            .by_id
            .entry(InstrumentId::from_metric(metric))
            .or_insert_with(|| self.create(metric))
            .clone();
        instrument.record(value, attributes);
        cache.by_address.insert(address, instrument);
    }

    fn create(&self, metric: &MetricDescription) -> Instrument {
        // `InstrumentKind` is `#[non_exhaustive]`; `Counter` and any future
        // variant both fall back to `Counter`.
        match metric.kind() {
            InstrumentKind::Histogram => {
                let builder = self
                    .meter
                    .f64_histogram(metric.instrument_name())
                    .with_description(metric.description())
                    .with_unit(metric.unit());
                let builder = match metric.boundaries() {
                    Some(boundaries) => builder.with_boundaries(boundaries.to_vec()),
                    None => builder,
                };
                Instrument::Histogram(builder.build())
            }
            InstrumentKind::Gauge => Instrument::Gauge(
                self.meter
                    .f64_gauge(metric.instrument_name())
                    .with_description(metric.description())
                    .with_unit(metric.unit())
                    .build(),
            ),
            InstrumentKind::UpDownCounter => Instrument::UpDownCounter(
                self.meter
                    .f64_up_down_counter(metric.instrument_name())
                    .with_description(metric.description())
                    .with_unit(metric.unit())
                    .build(),
            ),
            InstrumentKind::Counter | _ => Instrument::Counter(
                self.meter
                    .f64_counter(metric.instrument_name())
                    .with_description(metric.description())
                    .with_unit(metric.unit())
                    .build(),
            ),
        }
    }
}

impl std::fmt::Debug for InstrumentCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock};
    use std::time::Duration;

    use opentelemetry::metrics::noop::NoopMeterProvider;
    use opentelemetry::metrics::{Counter, InstrumentBuilder, InstrumentProvider, MeterProvider};
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};
    use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};

    use super::*;

    fn md(name: &'static str, kind: InstrumentKind) -> MetricDescription {
        MetricDescription::new(name, kind, "", "")
    }

    fn flushed_reader(exporter: InMemoryMetricExporter) -> PeriodicReader<InMemoryMetricExporter> {
        PeriodicReader::builder(exporter).with_interval(Duration::MAX).build()
    }

    fn record_samples(description: &MetricDescription, values: &[f64]) -> Vec<ResourceMetrics> {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder().with_reader(flushed_reader(exporter.clone())).build();
        let cache = InstrumentCache::new(provider.meter("cache"));

        for &value in values {
            cache.record(description, value, &[]);
        }

        provider.force_flush().unwrap();
        exporter.get_finished_metrics().unwrap()
    }

    #[test]
    fn mixed_case_name_is_borrowed_not_allocated() {
        // Every recording builds this key, so it must not copy the name.
        let id = InstrumentId::from_metric(&md("Foo.Bar", InstrumentKind::Histogram));
        assert!(matches!(id.name, Cow::Borrowed("Foo.Bar")));
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn names_that_differ_only_in_case_record_into_one_metric() {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder().with_reader(flushed_reader(exporter.clone())).build();
        let cache = InstrumentCache::new(provider.meter("cache"));

        // The cache keeps separate entries for the two spellings and relies on the SDK to merge them.
        cache.record(&md("Foo.Bar", InstrumentKind::Counter), 3.0, &[]);
        cache.record(&md("foo.bar", InstrumentKind::Counter), 7.0, &[]);
        provider.force_flush().unwrap();

        let batches = exporter.get_finished_metrics().unwrap();
        let metrics: Vec<_> = batches
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .collect();
        assert_eq!(metrics.len(), 1);
        // The first spelling names the merged instrument.
        assert_eq!(metrics[0].name(), "Foo.Bar");
        let AggregatedMetrics::F64(MetricData::Sum(sum)) = metrics[0].data() else {
            panic!("expected counter");
        };
        assert!((sum.data_points().next().unwrap().value() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn formats_cache_debug() {
        let cache = InstrumentCache::new(NoopMeterProvider::new().meter("cache"));

        assert!(format!("{cache:?}").contains("InstrumentCache"));
    }

    /// Counts the counters that a cache creates, and creates counters that record nothing.
    #[derive(Debug)]
    struct CountingInstruments(Arc<AtomicUsize>);

    impl InstrumentProvider for CountingInstruments {
        fn f64_counter(&self, _builder: InstrumentBuilder<'_, Counter<f64>>) -> Counter<f64> {
            self.0.fetch_add(1, Ordering::Relaxed);
            NoopMeterProvider::new().meter("noop").f64_counter("noop").build()
        }
    }

    #[test]
    fn equal_descriptions_at_other_addresses_share_an_instrument() {
        // A heap copy never shares its address with a string literal. A static
        // with the same bytes can, because optimized builds merge equal
        // constants.
        static NAME: LazyLock<String> = LazyLock::new(|| "test.requests".to_owned());
        let created = Arc::new(AtomicUsize::new(0));
        let cache = InstrumentCache::new(Meter::new(Arc::new(CountingInstruments(Arc::clone(&created)))));
        let literal = md("test.requests", InstrumentKind::Counter);
        let copy = md(NAME.as_str(), InstrumentKind::Counter);
        assert_ne!(literal.instrument_name().as_ptr(), copy.instrument_name().as_ptr());

        for _ in 0..2 {
            cache.record(&literal, 1.0, &[]);
            cache.record(&copy, 1.0, &[]);
        }

        assert_eq!(created.load(Ordering::Relaxed), 1);
        let instruments = cache.cache.get().unwrap().borrow();
        assert_eq!(instruments.by_address.len(), 2);
        assert_eq!(instruments.by_id.len(), 1);
    }

    #[test]
    fn descriptions_that_differ_only_in_description_or_unit_get_their_own_instruments() {
        // Statics share one address for every use, so only the differing text tells the descriptions apart.
        static NAME: &str = "test.requests";
        static UNSET: &str = "";
        let created = Arc::new(AtomicUsize::new(0));
        let cache = InstrumentCache::new(Meter::new(Arc::new(CountingInstruments(Arc::clone(&created)))));

        for metric in [
            MetricDescription::new(NAME, InstrumentKind::Counter, UNSET, UNSET),
            MetricDescription::new(NAME, InstrumentKind::Counter, "Requests", UNSET),
            MetricDescription::new(NAME, InstrumentKind::Counter, UNSET, "{request}"),
        ] {
            cache.record(&metric, 1.0, &[]);
        }

        assert_eq!(created.load(Ordering::Relaxed), 3);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn histogram_records_all_samples() {
        let description = MetricDescription::new("test.request.size", InstrumentKind::Histogram, "Request payload size", "By");

        let batches = record_samples(&description, &[3.0, 7.0]);

        let metric = batches
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .next()
            .unwrap();
        assert_eq!(metric.name(), description.instrument_name());
        assert_eq!(metric.description(), "Request payload size");
        assert_eq!(metric.unit(), "By");

        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
            panic!("expected histogram");
        };
        let point = histogram.data_points().next().unwrap();
        // A histogram must retain both measurements, not only the latest value.
        assert_eq!(point.count(), 2);
        assert!((point.sum() - 10.0).abs() < 1e-9);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn counter_accumulates_increments() {
        let batches = record_samples(&md("test.requests", InstrumentKind::Counter), &[3.0, 7.0]);

        let metric = batches
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .next()
            .unwrap();
        let AggregatedMetrics::F64(MetricData::Sum(sum)) = metric.data() else {
            panic!("expected counter");
        };
        // Counter descriptions must select a monotonic accumulator, not a gauge or up-down counter.
        assert!(sum.is_monotonic());
        assert!((sum.data_points().next().unwrap().value() - 10.0).abs() < 1e-9);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn gauge_records_latest_value() {
        let batches = record_samples(&md("test.queue_depth", InstrumentKind::Gauge), &[3.0, 7.0]);

        let metric = batches
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .next()
            .unwrap();
        let AggregatedMetrics::F64(MetricData::Gauge(gauge)) = metric.data() else {
            panic!("expected gauge");
        };
        // A gauge replaces its previous measurement instead of accumulating it.
        assert!((gauge.data_points().next().unwrap().value() - 7.0).abs() < 1e-9);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
    )]
    fn up_down_counter_accumulates_increments_and_decrements() {
        // Both signs must accumulate on the same instrument rather than replace its value.
        let batches = record_samples(&md("test.active_requests", InstrumentKind::UpDownCounter), &[3.0, -1.0]);

        let metric = batches
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .next()
            .unwrap();
        let AggregatedMetrics::F64(MetricData::Sum(sum)) = metric.data() else {
            panic!("expected up-down counter");
        };
        // A gauge would retain -1, and a monotonic counter cannot represent a decrement.
        assert!(!sum.is_monotonic());
        assert!((sum.data_points().next().unwrap().value() - 2.0).abs() < 1e-9);
    }

    #[test]
    fn same_name_different_kind_is_not_equal() {
        let h = InstrumentId::from_metric(&md("foo.bar", InstrumentKind::Histogram));
        let g = InstrumentId::from_metric(&md("foo.bar", InstrumentKind::Gauge));
        let c = InstrumentId::from_metric(&md("foo.bar", InstrumentKind::UpDownCounter));
        assert_ne!(h, g);
        assert_ne!(h, c);
        assert_ne!(g, c);
    }

    #[test]
    fn emit_kind_maps_to_otel_kind() {
        let h = InstrumentId::from_metric(&md("x", InstrumentKind::Histogram));
        let g = InstrumentId::from_metric(&md("x", InstrumentKind::Gauge));
        let c = InstrumentId::from_metric(&md("x", InstrumentKind::UpDownCounter));
        let ct = InstrumentId::from_metric(&md("x", InstrumentKind::Counter));
        assert_eq!(h.kind, OtelInstrumentKind::Histogram);
        assert_eq!(g.kind, OtelInstrumentKind::Gauge);
        assert_eq!(c.kind, OtelInstrumentKind::UpDownCounter);
        assert_eq!(ct.kind, OtelInstrumentKind::Counter);
    }

    #[test]
    fn description_and_unit_are_part_of_the_key() {
        let base = MetricDescription::new("foo.bar", InstrumentKind::Histogram, "", "");
        let with_desc = MetricDescription::new("foo.bar", InstrumentKind::Histogram, "Some metric", "");
        let with_unit = MetricDescription::new("foo.bar", InstrumentKind::Histogram, "", "ms");

        assert_ne!(InstrumentId::from_metric(&base), InstrumentId::from_metric(&with_desc));
        assert_ne!(InstrumentId::from_metric(&base), InstrumentId::from_metric(&with_unit));
    }

    #[test]
    fn description_and_unit_are_propagated_to_id() {
        let id = InstrumentId::from_metric(&MetricDescription::new("foo.bar", InstrumentKind::Histogram, "Some metric", "ms"));
        assert_eq!(id.description, "Some metric");
        assert_eq!(id.unit, "ms");
    }
}
