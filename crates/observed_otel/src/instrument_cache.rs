// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Metric instrument cache used by [`MetricEventProcessor`](crate::MetricEventProcessor).
//!
//! Instruments are created lazily on first use and cached for subsequent
//! recordings. All threads share the cache. A lookup takes no lock and uses no
//! thread-local storage, so a thread-local destructor can still record while
//! its thread exits.

use std::any::type_name;
use std::borrow::Cow;
use std::hash::BuildHasher;
use std::sync::{Mutex, OnceLock, PoisonError};

use observed::metadata::{InstrumentKind, MetricDescription};
use opentelemetry::metrics::Meter;
use opentelemetry_sdk::metrics::InstrumentKind as OtelInstrumentKind;
use rustc_hash::{FxBuildHasher, FxHashMap};

/// How many descriptions the first table of a cache has room for.
///
/// A processor usually records a few dozen metrics, so the first table rarely
/// fills. When a window is full, the cache links a table with twice the room,
/// so a larger value only costs memory, about 90 bytes per entry in each
/// metric processor. The value must be a power of two, because the low bits of
/// a hash select the first entry of a window.
const FIRST_CAPACITY: usize = 64;

/// How many entries can hold a description, counted from the entry that the
/// hash of the description selects.
///
/// A lookup for a description that a table does not hold reads up to this
/// many entries of the table, so the value bounds the cost of such a lookup.
/// A smaller value fills windows sooner, so the cache links more tables.
const WINDOW: usize = 8;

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

/// An instrument that a cache remembers by the address of its description.
type Entry = OnceLock<(DescriptionAddress, Instrument)>;

/// Instruments by [`DescriptionAddress`], in entries that are set once and
/// never cleared.
///
/// A description takes the first free entry of its window. If every entry of
/// the window holds another description, it goes to the next table, which has
/// twice the room.
struct Table {
    /// How many descriptions the table has room for, a power of two.
    capacity: usize,
    /// `capacity + WINDOW - 1` entries, so that no window wraps around.
    entries: Box<[Entry]>,
    /// The table for descriptions whose window in this table is full.
    next: OnceLock<Box<Self>>,
}

impl Table {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            // #[gamma::skip(range.exclusive_to_inclusive, arith.sub_to_add, arith.sub_to_div, expr.increment, literal.int_decrement, tag = "equivalent", reason = "Entries after the end of the last window are never read.")]
            entries: (0..capacity + WINDOW - 1).map(|_| Entry::new()).collect(),
            next: OnceLock::new(),
        }
    }

    /// Returns the entries that can hold a description with this `hash`, in
    /// the order of the search.
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "Any first entry below the capacity keeps every search correct. The hash only spreads descriptions, so that fewer tables link.")]
    // #[gamma::skip(fn_value.empty_collection, tag = "outofmem", reason = "Without entries, every window is full, so the search links ever larger tables until the memory runs out.")]
    fn window(&self, hash: u64) -> &[Entry] {
        #[expect(clippy::cast_possible_truncation, reason = "only the low bits of the hash select the first entry")]
        let first = hash as usize & (self.capacity - 1);
        self.entries
            .get(first..first + WINDOW)
            .expect("a table has WINDOW - 1 more entries than its capacity, and the first entry is below the capacity")
    }
}

/// Cache of `OTel` metric instruments, shared by all threads.
///
/// A recording first looks up the instrument by the addresses of the
/// description's strings. This lookup takes no lock and uses no thread-local
/// storage. On a miss, the recording looks up or creates the instrument by
/// [`InstrumentId`] under a lock, so equal descriptions at different addresses
/// share one instrument, and remembers it by address. Descriptions are
/// compile-time constants, so each address misses once per cache.
pub(crate) struct InstrumentCache {
    meter: Meter,
    /// The instruments by description address.
    by_address: Table,
    /// The instruments by [`InstrumentId`]. Only a recording that misses
    /// `by_address` takes the lock.
    by_id: Mutex<FxHashMap<InstrumentId, Instrument>>,
}

impl InstrumentCache {
    /// Creates a new empty instrument cache backed by the given meter.
    pub(crate) fn new(meter: Meter) -> Self {
        // #[gamma::skip(expr.increment, expr.decrement, tag = "equivalent", reason = "A capacity that is not a power of two leaves entries unused, but every window stays within its table.")]
        Self::with_first_capacity(meter, FIRST_CAPACITY)
    }

    fn with_first_capacity(meter: Meter, capacity: usize) -> Self {
        Self {
            meter,
            by_address: Table::new(capacity),
            by_id: Mutex::default(),
        }
    }

    /// Resolves the instrument for the given metric description (creating and
    /// caching it on first use), then records the data point.
    pub(crate) fn record(&self, metric: &MetricDescription, value: f64, attributes: &[opentelemetry::KeyValue]) {
        let address = DescriptionAddress::of(metric);
        let hash = FxBuildHasher.hash_one(&address);
        if let Some(instrument) = self.find(&address, hash) {
            instrument.record(value, attributes);
            return;
        }
        self.insert(metric, address, hash).record(value, attributes);
    }

    /// Returns the tables of the cache, the first one first.
    fn tables(&self) -> impl Iterator<Item = &Table> {
        std::iter::successors(Some(&self.by_address), |table| table.next.get().map(Box::as_ref))
    }

    /// Returns the instrument that the cache remembers for `address`.
    fn find(&self, address: &DescriptionAddress, hash: u64) -> Option<&Instrument> {
        for table in self.tables() {
            for entry in table.window(hash) {
                match entry.get() {
                    Some((remembered, instrument)) if remembered == address => return Some(instrument),
                    Some(_) => {}
                    // A description takes the first free entry of its window,
                    // and no entry is cleared, so a free entry ends the search.
                    None => return None,
                }
            }
        }
        None
    }

    /// Finds or creates the instrument for `metric`, and remembers it by
    /// `address`.
    #[cold]
    fn insert(&self, metric: &MetricDescription, address: DescriptionAddress, hash: u64) -> Instrument {
        let mut by_id = self.by_id.lock().unwrap_or_else(PoisonError::into_inner);
        self.insert_into(&self.by_address, &mut by_id, metric, address, hash)
    }

    /// Finds or creates the instrument for `metric`, and remembers it by
    /// `address` in `table` or in a table that `table` links.
    ///
    /// The caller holds the lock of `by_id`.
    fn insert_into(
        &self,
        table: &Table,
        by_id: &mut FxHashMap<InstrumentId, Instrument>,
        metric: &MetricDescription,
        address: DescriptionAddress,
        hash: u64,
    ) -> Instrument {
        for entry in table.window(hash) {
            match entry.get() {
                // Another thread remembered the address while this one waited for the lock.
                Some((remembered, instrument)) if *remembered == address => return instrument.clone(),
                Some(_) => {}
                None => {
                    let instrument = by_id
                        .entry(InstrumentId::from_metric(metric))
                        .or_insert_with(|| self.create(metric))
                        .clone();
                    // Entries are set only under the lock, so the entry is still free.
                    let _ = entry.set((address, instrument.clone()));
                    return instrument;
                }
            }
        }
        let next = table.next.get_or_init(|| Box::new(Table::new(table.capacity * 2)));
        self.insert_into(next, by_id, metric, address, hash)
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
        assert_eq!(remembered(&cache), 2);
        assert_eq!(cache.by_id.lock().unwrap().len(), 1);
    }

    /// Returns how many description addresses `cache` remembers.
    fn remembered(cache: &InstrumentCache) -> usize {
        let mut count = 0;
        let mut table = Some(&cache.by_address);
        while let Some(current) = table {
            count += current.entries.iter().filter(|entry| entry.get().is_some()).count();
            table = current.next.get().map(Box::as_ref);
        }
        count
    }

    #[test]
    fn threads_share_instruments() {
        let created = Arc::new(AtomicUsize::new(0));
        let cache = InstrumentCache::new(Meter::new(Arc::new(CountingInstruments(Arc::clone(&created)))));
        let metric = md("test.requests", InstrumentKind::Counter);

        cache.record(&metric, 1.0, &[]);
        std::thread::scope(|scope| {
            scope.spawn(|| cache.record(&metric, 1.0, &[]));
        });

        assert_eq!(created.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn full_windows_link_tables_with_twice_the_room() {
        const NAMES: [&str; 20] = [
            "m00", "m01", "m02", "m03", "m04", "m05", "m06", "m07", "m08", "m09", "m10", "m11", "m12", "m13", "m14", "m15", "m16", "m17",
            "m18", "m19",
        ];
        let created = Arc::new(AtomicUsize::new(0));
        // With room for one description, all descriptions share one window in the first table.
        let cache = InstrumentCache::with_first_capacity(Meter::new(Arc::new(CountingInstruments(Arc::clone(&created)))), 1);

        for _ in 0..2 {
            for name in NAMES {
                cache.record(&md(name, InstrumentKind::Counter), 1.0, &[]);
            }
        }

        assert_eq!(created.load(Ordering::Relaxed), NAMES.len());
        assert_eq!(remembered(&cache), NAMES.len());
        assert_eq!(cache.by_address.next.get().unwrap().capacity, 2);
        for name in NAMES {
            assert!(is_remembered(&cache, &md(name, InstrumentKind::Counter)), "{name}");
        }
    }

    /// Returns `true` if a lookup without the lock finds the instrument for `metric`.
    fn is_remembered(cache: &InstrumentCache, metric: &MetricDescription) -> bool {
        let address = DescriptionAddress::of(metric);
        cache.find(&address, FxBuildHasher.hash_one(&address)).is_some()
    }

    #[test]
    fn recorded_descriptions_are_found_without_the_lock() {
        const NAMES: [&str; 5] = ["first", "second", "third", "fourth", "fifth"];
        let cache = InstrumentCache::new(NoopMeterProvider::new().meter("cache"));

        for name in NAMES {
            cache.record(&md(name, InstrumentKind::Counter), 1.0, &[]);
        }

        for name in NAMES {
            assert!(is_remembered(&cache, &md(name, InstrumentKind::Counter)), "{name}");
        }
        // Five descriptions cannot fill a window of eight, so the cache links no table.
        assert!(cache.by_address.next.get().is_none());
    }

    #[test]
    fn a_thread_that_waited_for_the_lock_uses_the_remembered_instrument() {
        let created = Arc::new(AtomicUsize::new(0));
        let cache = InstrumentCache::new(Meter::new(Arc::new(CountingInstruments(Arc::clone(&created)))));
        let metric = md("test.requests", InstrumentKind::Counter);
        let hash = FxBuildHasher.hash_one(DescriptionAddress::of(&metric));

        // Both threads missed the lookup, then took the lock one after the other.
        cache.insert(&metric, DescriptionAddress::of(&metric), hash);
        cache.insert(&metric, DescriptionAddress::of(&metric), hash);

        assert_eq!(created.load(Ordering::Relaxed), 1);
        assert_eq!(remembered(&cache), 1);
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
