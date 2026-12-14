// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime};

pub(super) use super::runtime::RuntimeTaskSummary;

pub(super) struct CapturedSnapshot {
    pub(super) model: seismograph_model::Model,
    pub(super) heap_error: Option<String>,
    pub(super) hotspots: OnceLock<Result<seismograph_model::hotspot::Report, String>>,
    pub(super) metadata: CaptureMetadata,
    pub(super) captured_at: Option<SystemTime>,
    pub(super) captured_instant: Option<Instant>,
    pub(super) filter_index: Option<Arc<super::filter_index::FilterIndex>>,
    pub(super) ui: UiQueries,
}

#[derive(Default)]
pub(super) struct UiQueries {
    pub(super) allocations: Mutex<super::allocation_ui::Queries>,
    pub(super) cache: Mutex<super::cache_ui::Queries>,
    pub(super) io: Mutex<super::io_ui::Queries>,
    pub(super) primitives: Mutex<super::primitive_ui::Queries>,
    pub(super) threads: Mutex<super::thread_ui::Queries>,
    pub(super) runtime: Mutex<super::runtime_model_ui::Queries>,
    pub(super) task_history: Mutex<super::task_events_model_ui::Queries>,
}

#[derive(Default)]
pub(super) struct CaptureMetadata {
    pub(super) allocation_counters: Option<AllocationCounters>,
}

pub(super) struct AllocationCounters {
    pub(super) thread_count: u64,
    pub(super) total_events: u64,
    pub(super) retained_events: u64,
    pub(super) lost_events: u64,
}

impl CapturedSnapshot {
    pub(super) const fn model(&self) -> &seismograph_model::Model {
        &self.model
    }

    pub(super) fn native_heaps(&self) -> Option<&seismograph_model::heaps::NativeHeapModel> {
        self.model.heaps().native()
    }

    pub(super) fn mimalloc_heaps(&self) -> Option<&seismograph_model::heaps::MimallocModel> {
        self.model.heaps().mimalloc()
    }

    pub(super) fn source_total_events(&self) -> u64 {
        // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "Model construction always stores reported as Some(total_events) for both full and filtered captures.")]
        self.model.capture().events().summary().reported.unwrap_or(0)
    }

    pub(super) fn source_lost_events(&self) -> u64 {
        // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "Model construction always stores lost as Some(lost_events) for both full and filtered captures.")]
        self.model.capture().events().summary().lost.unwrap_or(0)
    }

    pub(super) fn visible_thread_count(&self) -> usize {
        let hidden = self
            .model
            .capture()
            .thread_logs()
            .iter()
            .filter(|thread| thread.name.starts_with("seismograph-monitor"))
            .map(|thread| thread.thread_id)
            .collect::<HashSet<_>>();
        self.model
            .threads()
            .threads()
            .iter()
            .filter(|thread| !hidden.contains(&thread.id()))
            .count()
    }

    pub(super) fn hotspots(&self) -> Result<&seismograph_model::hotspot::Report, &str> {
        self.hotspots
            .get_or_init(|| Ok(seismograph_model::hotspot::Analyzer::default().analyze(self.model())))
            .as_ref()
            .map_err(String::as_str)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AllocationStackFilter {
    Application,
    All,
}

impl AllocationStackFilter {
    pub(super) const fn toggle(self) -> Self {
        match self {
            Self::Application => Self::All,
            Self::All => Self::Application,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Application => "application frames",
            Self::All => "all frames",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrimitiveSort {
    Events,
    Objects,
    Threads,
    Hotspots,
}

impl PrimitiveSort {
    pub(super) const fn next(self) -> Self {
        match self {
            Self::Events => Self::Objects,
            Self::Objects => Self::Threads,
            Self::Threads => Self::Hotspots,
            Self::Hotspots => Self::Events,
        }
    }

    pub(super) const fn previous(self) -> Self {
        match self {
            Self::Events => Self::Hotspots,
            Self::Objects => Self::Events,
            Self::Threads => Self::Objects,
            Self::Hotspots => Self::Threads,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AllocationSort {
    Allocations,
    AllocatedBytes,
    AverageBytes,
    MaximumBytes,
    LiveAllocations,
    LiveBytes,
}

impl AllocationSort {
    pub(super) const fn next(self) -> Self {
        match self {
            Self::Allocations => Self::AllocatedBytes,
            Self::AllocatedBytes => Self::AverageBytes,
            Self::AverageBytes => Self::MaximumBytes,
            Self::MaximumBytes => Self::LiveAllocations,
            Self::LiveAllocations => Self::LiveBytes,
            Self::LiveBytes => Self::Allocations,
        }
    }

    pub(super) const fn previous(self) -> Self {
        match self {
            Self::Allocations => Self::LiveBytes,
            Self::AllocatedBytes => Self::Allocations,
            Self::AverageBytes => Self::AllocatedBytes,
            Self::MaximumBytes => Self::AverageBytes,
            Self::LiveAllocations => Self::MaximumBytes,
            Self::LiveBytes => Self::LiveAllocations,
        }
    }
}

const PRIMITIVE_INTERNAL_SYMBOLS: &[&str] = &["performables::", "seismograph::", "std::", "alloc::", "core::", "backtrace::"];

const PRIMITIVE_INTERNAL_PATHS: &[&str] = &[
    "/performables/",
    "/seismograph/",
    "/library/std/src/",
    "/library/alloc/src/",
    "/library/core/src/",
];

const ALLOCATION_INTERNAL_SYMBOLS: &[&str] = &[
    "rallocator::",
    "seismograph::",
    "seismograph_rallocator::",
    "std::",
    "alloc::",
    "core::",
];

const ALLOCATION_INTERNAL_PATHS: &[&str] = &[
    "/rallocator/",
    "/seismograph/",
    "/seismograph_rallocator/",
    "/library/std/src/",
    "/library/alloc/src/",
    "/library/core/src/",
];

pub(super) fn filtered_stack_with<'a>(
    stack: &[u64],
    mut lookup_fn: impl FnMut(u64) -> Option<&'a seismograph_rallocator::callers::AddressLookup>,
    filter: AllocationStackFilter,
    allocation: bool,
) -> Vec<String> {
    let is_internal = if allocation {
        is_internal_allocation_frame
    } else {
        is_internal_primitive_frame
    };
    let frames = stack
        .iter()
        .filter_map(|address| {
            let lookup = lookup_fn(*address);
            (filter == AllocationStackFilter::All || !is_internal(lookup)).then(|| format_hotspot_frame(*address, lookup))
        })
        .collect::<Vec<_>>();
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "For the All filter, nonempty input always produces a nonempty frame list, while empty input fails the nested nonempty-stack check.")]
    if filter == AllocationStackFilter::Application {
        if frames.is_empty() && !stack.is_empty() {
            vec!["No application frames after filtering".into()]
        } else {
            frames
        }
    } else {
        frames
    }
}

pub(super) fn first_filtered_frame_with<'a>(
    stack: &[u64],
    mut lookup_fn: impl FnMut(u64) -> Option<&'a seismograph_rallocator::callers::AddressLookup>,
    filter: AllocationStackFilter,
    allocation: bool,
) -> Option<String> {
    if stack.is_empty() {
        return None;
    }
    let is_internal = if allocation {
        is_internal_allocation_frame
    } else {
        is_internal_primitive_frame
    };
    let first = stack.iter().find_map(|address| {
        let lookup = lookup_fn(*address);
        (filter == AllocationStackFilter::All || !is_internal(lookup)).then(|| format_hotspot_frame(*address, lookup))
    });
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "All mode accepts every frame on a non-empty stack, so first is always Some and both branches yield the same Option.")]
    if filter == AllocationStackFilter::Application {
        Some(first.unwrap_or_else(|| "No application frames after filtering".into()))
    } else {
        first
    }
}

#[cfg(test)]
pub(super) fn hotspot_stack(
    stack: &[u64],
    lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
    filter: AllocationStackFilter,
) -> Vec<String> {
    filtered_stack_with(stack, |address| lookups.get(&address).copied(), filter, true)
}

#[cfg(test)]
pub(super) fn primitive_stack(
    stack: &[u64],
    lookups: &HashMap<u64, &seismograph_rallocator::callers::AddressLookup>,
    filter: AllocationStackFilter,
) -> Vec<String> {
    filtered_stack_with(stack, |address| lookups.get(&address).copied(), filter, false)
}

fn is_internal_frame(lookup: Option<&seismograph_rallocator::callers::AddressLookup>, symbols: &[&str], paths: &[&str]) -> bool {
    let Some(lookup) = lookup else {
        return false;
    };
    if lookup.symbol.as_deref().is_some_and(|symbol| {
        let symbol = symbol.trim_start_matches('<');
        symbols.iter().any(|prefix| symbol.starts_with(prefix))
    }) {
        return true;
    }
    lookup.filename.as_deref().is_some_and(|filename| {
        let filename = filename.replace('\\', "/").to_ascii_lowercase();
        paths.iter().any(|segment| filename.contains(segment))
    })
}

pub(super) fn is_internal_primitive_frame(lookup: Option<&seismograph_rallocator::callers::AddressLookup>) -> bool {
    is_internal_frame(lookup, PRIMITIVE_INTERNAL_SYMBOLS, PRIMITIVE_INTERNAL_PATHS)
}

pub(super) fn is_internal_allocation_frame(lookup: Option<&seismograph_rallocator::callers::AddressLookup>) -> bool {
    is_internal_frame(lookup, ALLOCATION_INTERNAL_SYMBOLS, ALLOCATION_INTERNAL_PATHS)
}

pub(super) fn lookup_symbol_name(snapshot: &CapturedSnapshot, address: seismograph::recorder::event::Address) -> Option<&str> {
    if let Some(index) = snapshot.filter_index.as_ref() {
        return index.lookup_address(address.get()).and_then(|lookup| lookup.symbol.as_deref());
    }
    snapshot
        .model()
        .capture()
        .symbols()
        .iter()
        .find(|symbol| symbol.address == address)
        .and_then(|symbol| symbol.name.as_deref())
}

pub(super) fn format_captured_frames(snapshot: &CapturedSnapshot, frames: &[seismograph::recorder::event::Address]) -> Vec<String> {
    let format_entry = |name: Option<&str>, filename: Option<&str>, line: Option<u32>, column: Option<u32>| {
        let name = name.unwrap_or("<unknown>");
        match (filename, line, column) {
            (Some(file), Some(line), Some(column)) => format!("{name} ({file}:{line}:{column})"),
            (Some(file), Some(line), None) => format!("{name} ({file}:{line})"),
            _ => name.to_owned(),
        }
    };
    if let Some(index) = snapshot.filter_index.as_ref() {
        return frames
            .iter()
            .map(|address| {
                index.lookup_address(address.get()).map_or_else(
                    || format!("0x{:x}", address.get()),
                    |lookup| format_entry(lookup.symbol.as_deref(), lookup.filename.as_deref(), lookup.line, lookup.column),
                )
            })
            .collect();
    }
    let symbols = snapshot.model().capture().symbols();
    frames
        .iter()
        .map(|address| {
            symbols.iter().find(|symbol| symbol.address == *address).map_or_else(
                || format!("0x{:x}", address.get()),
                |symbol| format_entry(symbol.name.as_deref(), symbol.filename.as_deref(), symbol.line, symbol.column),
            )
        })
        .collect()
}

pub(super) fn format_hotspot_frame(address: u64, lookup: Option<&seismograph_rallocator::callers::AddressLookup>) -> String {
    let Some(lookup) = lookup else {
        return format!("0x{address:016x}");
    };
    let symbol = lookup.symbol.clone().unwrap_or_else(|| format!("0x{address:016x}"));
    let Some(filename) = &lookup.filename else {
        return symbol;
    };
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "The two-element char pattern is an unordered set of path separators, so reversing it matches the same positions.")]
    let filename = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match lookup.line {
        Some(line) => format!("{symbol} ({filename}:{line})"),
        None => format!("{symbol} ({filename})"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::{ThreadId, ThreadLog};
    use seismograph::snapshot::DecodedSnapshot;
    use seismograph_model::operations::Family as PrimitiveKind;
    use seismograph_rallocator::callers::{AddressLookup, AddressLookupFields};

    use super::{
        AllocationSort, AllocationStackFilter, PrimitiveSort, format_hotspot_frame, hotspot_stack, is_internal_allocation_frame,
        is_internal_primitive_frame, primitive_stack,
    };

    fn event(thread_id: u64, sequence: u64) -> Event {
        Event::new(
            ThreadId::new(thread_id),
            EventSequence::new(sequence),
            EventKind::MutexAccess,
            EventPayload::Object(ObjectId::new(sequence)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
    }

    fn lookup(address: u64, symbol: Option<&str>, filename: Option<&str>, line: Option<u32>) -> AddressLookup {
        AddressLookup::from_fields(AddressLookupFields {
            address,
            symbol: symbol.map(str::to_owned),
            filename: filename.map(str::to_owned),
            line,
            column: None,
        })
    }

    #[test]
    fn capture_counts_and_monitor_thread_visibility_use_the_recorded_model() {
        let snapshot = super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.total_events = 9;
                value.lost_events = 4;
                value.threads = vec![
                    ThreadLog::new(ThreadId::new(1)).total_events(1).name("worker"),
                    ThreadLog::new(ThreadId::new(2)).total_events(1).name("seismograph-monitor-reader"),
                    ThreadLog::new(ThreadId::new(3)).total_events(1).name("worker-seismograph-monitor"),
                ];
                value.events = vec![event(1, 1), event(2, 2), event(3, 3)];
                value
            };
            value
        })
        .unwrap();

        assert_eq!(snapshot.source_total_events(), 9);
        assert_eq!(snapshot.source_lost_events(), 4);
        assert_eq!(snapshot.visible_thread_count(), 2);
        assert!(snapshot.native_heaps().is_none());
        assert!(snapshot.mimalloc_heaps().is_none());

        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        assert_eq!(empty.source_total_events(), 0);
        assert_eq!(empty.source_lost_events(), 0);
        let visible = |name: &str| {
            super::super::snapshot::prepare({
                let mut value = DecodedSnapshot::new();
                value.events = {
                    let mut value = Events::new();
                    value.threads = vec![ThreadLog::new(ThreadId::new(1)).total_events(1).name(name)];
                    value.events = vec![event(1, 1)];
                    value
                };
                value
            })
            .unwrap()
            .visible_thread_count()
        };
        assert_eq!(visible("seismograph-monitor-reader"), 0);
        assert_eq!(visible("worker-seismograph-monitor"), 1);
    }

    #[test]
    fn model_enum_navigation_and_labels_cover_every_variant() {
        assert_eq!(
            PrimitiveKind::PRIMITIVES.map(|kind| (super::super::formatting::family_label(kind), kind.operations().len())),
            [
                ("Arc", 5),
                ("Mutex", 6),
                ("RwLock", 9),
                ("Barrier", 3),
                ("Condvar", 3),
                ("Notify", 3),
                ("Semaphore", 3),
                ("AtomicWaker", 3),
                ("OnceLock / LazyLock", 3),
                ("Channel", 6),
            ]
        );
        assert_eq!(
            [
                AllocationSort::Allocations,
                AllocationSort::AllocatedBytes,
                AllocationSort::AverageBytes,
                AllocationSort::MaximumBytes,
                AllocationSort::LiveAllocations,
                AllocationSort::LiveBytes,
            ]
            .map(|sort| (sort.next(), sort.previous())),
            [
                (AllocationSort::AllocatedBytes, AllocationSort::LiveBytes),
                (AllocationSort::AverageBytes, AllocationSort::Allocations),
                (AllocationSort::MaximumBytes, AllocationSort::AllocatedBytes),
                (AllocationSort::LiveAllocations, AllocationSort::AverageBytes),
                (AllocationSort::LiveBytes, AllocationSort::MaximumBytes),
                (AllocationSort::Allocations, AllocationSort::LiveAllocations),
            ]
        );
        assert_eq!(
            [
                PrimitiveSort::Events,
                PrimitiveSort::Objects,
                PrimitiveSort::Threads,
                PrimitiveSort::Hotspots,
            ]
            .map(|sort| (sort.next(), sort.previous())),
            [
                (PrimitiveSort::Objects, PrimitiveSort::Hotspots),
                (PrimitiveSort::Threads, PrimitiveSort::Events),
                (PrimitiveSort::Hotspots, PrimitiveSort::Objects),
                (PrimitiveSort::Events, PrimitiveSort::Threads),
            ]
        );
        assert_eq!(
            (AllocationStackFilter::Application.toggle(), AllocationStackFilter::All.toggle()),
            (AllocationStackFilter::All, AllocationStackFilter::Application)
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one table-driven test verifies every stack-filter and fallback-formatting contract together"
    )]
    fn stack_filters_and_formatting_cover_windows_paths_markers_and_missing_metadata() {
        for (filename, primitive, allocation) in [
            (r"C:\SRC\PERFORMABLES\src\sync.rs", true, false),
            (r"C:\SRC\RALLOCATOR\src\alloc.rs", false, true),
            (r"C:\SRC\SEISMOGRAPH\src\lib.rs", true, true),
            (r"C:\RUST\LIBRARY\STD\SRC\thread.rs", true, true),
            (r"C:\SRC\APPLICATION\src\main.rs", false, false),
        ] {
            let entry = lookup(1, None, Some(filename), None);
            assert_eq!(is_internal_primitive_frame(Some(&entry)), primitive, "{filename}");
            assert_eq!(is_internal_allocation_frame(Some(&entry)), allocation, "{filename}");
        }

        let primitive_symbols = [
            "performables::operation",
            "seismograph::record",
            "seismograph::recorder::try_record",
            "std::thread::spawn",
            "alloc::vec::Vec",
            "core::option::Option",
            "backtrace::trace",
        ];
        let primitive_files = [
            "/repo/performables/src/lib.rs",
            "/repo/seismograph/src/lib.rs",
            "/rust/library/std/src/thread.rs",
            "/rust/library/alloc/src/vec.rs",
            "/rust/library/core/src/option.rs",
        ];
        let allocation_symbols = [
            "rallocator::allocate",
            "seismograph::record",
            "seismograph::recorder::try_record",
            "seismograph_rallocator::capture",
            "std::alloc::alloc",
            "alloc::alloc::alloc",
            "core::ptr::write",
        ];
        let allocation_files = [
            "/repo/rallocator/src/lib.rs",
            "/repo/seismograph/src/lib.rs",
            "/repo/seismograph_rallocator/src/lib.rs",
            "/rust/library/std/src/alloc.rs",
            "/rust/library/alloc/src/alloc.rs",
            "/rust/library/core/src/ptr.rs",
        ];
        assert_eq!(
            (
                primitive_symbols.map(|symbol| is_internal_primitive_frame(Some(&lookup(1, Some(symbol), None, None)))),
                primitive_files.map(|filename| is_internal_primitive_frame(Some(&lookup(1, None, Some(filename), None)))),
                allocation_symbols.map(|symbol| is_internal_allocation_frame(Some(&lookup(1, Some(symbol), None, None)))),
                allocation_files.map(|filename| is_internal_allocation_frame(Some(&lookup(1, None, Some(filename), None)))),
                is_internal_primitive_frame(Some(&lookup(1, Some("app::run"), Some("/repo/app.rs"), None))),
                is_internal_allocation_frame(Some(&lookup(1, Some("app::run"), Some("/repo/app.rs"), None))),
                is_internal_primitive_frame(None),
                is_internal_allocation_frame(None),
            ),
            ([true; 7], [true; 5], [true; 7], [true; 6], false, false, false, false)
        );

        let entries = [
            lookup(1, Some("<std::alloc::allocate>"), None, None),
            lookup(2, Some("app::run"), Some(r"C:\src\app.rs"), Some(7)),
            lookup(3, None, Some(r"C:\src\file.rs"), None),
        ];
        let lookups = entries.iter().map(|entry| (entry.address, entry)).collect::<HashMap<_, _>>();
        assert_eq!(
            (
                hotspot_stack(&[1, 2], &lookups, AllocationStackFilter::Application),
                hotspot_stack(&[1, 2], &lookups, AllocationStackFilter::All).len(),
                primitive_stack(&[1], &lookups, AllocationStackFilter::Application),
                primitive_stack(&[1, 2], &lookups, AllocationStackFilter::All).len(),
                hotspot_stack(&[1], &lookups, AllocationStackFilter::Application),
                hotspot_stack(&[4], &lookups, AllocationStackFilter::Application),
                format_hotspot_frame(3, lookups.get(&3).copied()),
                format_hotspot_frame(4, None),
            ),
            (
                vec!["app::run (app.rs:7)".to_owned()],
                2,
                vec!["No application frames after filtering".to_owned()],
                2,
                vec!["No application frames after filtering".to_owned()],
                vec!["0x0000000000000004".to_owned()],
                "0x0000000000000003 (file.rs)".to_owned(),
                "0x0000000000000004".to_owned(),
            )
        );

        // `first_filtered_frame_with` edge cases: empty, all-internal, and All filter.
        assert_eq!(
            super::first_filtered_frame_with(&[], |addr| lookups.get(&addr).copied(), AllocationStackFilter::Application, true),
            None
        );
        assert_eq!(
            super::first_filtered_frame_with(&[1], |addr| lookups.get(&addr).copied(), AllocationStackFilter::Application, true),
            Some("No application frames after filtering".to_owned())
        );
        assert_eq!(
            super::first_filtered_frame_with(&[1], |addr| lookups.get(&addr).copied(), AllocationStackFilter::All, true),
            Some("<std::alloc::allocate>".to_owned())
        );

        // Fallback symbol lookup/formatting when `filter_index` is absent.
        let mut decoded = DecodedSnapshot::new();
        decoded.symbols = [
            (0x10, "app::alpha", Some("a.rs"), Some(1), Some(2)),
            (0x20, "app::beta", Some("b.rs"), Some(3), None),
        ]
        .into_iter()
        .map(|(addr, name, file, line, col)| {
            let mut sym = seismograph::snapshot::Symbol::new(seismograph::recorder::event::Address::new(addr));
            sym.name = Some(name.into());
            sym.filename = file.map(str::to_owned);
            sym.line = line;
            sym.column = col;
            sym
        })
        .collect();
        let mut capture = super::super::snapshot::prepare(decoded).unwrap();
        capture.filter_index = None;
        assert_eq!(
            super::lookup_symbol_name(&capture, seismograph::recorder::event::Address::new(0x20)),
            Some("app::beta")
        );
        assert_eq!(
            super::format_captured_frames(
                &capture,
                &[
                    seismograph::recorder::event::Address::new(0x10),
                    seismograph::recorder::event::Address::new(0x20),
                    seismograph::recorder::event::Address::new(0x30),
                ]
            ),
            ["app::alpha (a.rs:1:2)", "app::beta (b.rs:3)", "0x30"]
        );
    }
}
