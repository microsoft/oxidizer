// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public hotspot analysis and report contracts.

#![cfg(not(miri))] // pure safe offline hotspot analysis is covered natively and under cargo careful; other seismograph_model tests cover Miri.
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod snapshots;

use seismograph::Location;
use seismograph::recorder::Policies;
use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
use seismograph::recorder::thread::ThreadId;
use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot, Symbol};
use seismograph_model::Model;
use seismograph_model::filter::{Filter, RuntimeStackMode};
use seismograph_model::hotspot::{Analysis, Analyzer, Category, Config, Finding, FindingKind, FindingSource, Severity};

struct FixedAnalysis {
    findings: Vec<Finding>,
}

impl Analysis for FixedAnalysis {
    fn analyze(&self, _model: &Model, _config: &Config) -> Vec<Finding> {
        self.findings.clone()
    }
}

fn finding(kind: FindingKind, title: &str, location: &str, score: u64) -> Finding {
    Finding {
        severity: Severity::High,
        kind,
        title: title.into(),
        evidence: "retained evidence".into(),
        location: location.into(),
        explanation: "The evidence can delay work.".into(),
        next_step: "Reduce the measured work and compare the same workload.".into(),
        score,
        source: None,
    }
}

fn empty_model(total_events: u64, lost_events: u64) -> Model {
    Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = total_events;
            value.lost_events = lost_events;
            value
        };
        value
    })
    .unwrap()
}

#[test]
fn configuration_deserializes_partial_jiff_durations_and_round_trips() {
    let config: Config = serde_json::from_str(
        r#"{
            "contention_events": 1,
            "long_async_poll": "5ms",
            "slow_task_poll": "250us",
            "long_blocking_queue": "PT0.025S",
            "max_findings": 40
        }"#,
    )
    .unwrap();
    snapshots::assert_debug_snapshot!("configuration", config);
    let serialized = serde_json::to_string(&config).unwrap();
    let restored: Config = serde_json::from_str(&serialized).unwrap();
    assert_eq!(restored, config);
    let analyzer = Analyzer::new(config.clone());
    assert_eq!(analyzer.config(), &config);
    assert!(format!("{analyzer:?}").contains("analyses: 5"));
}

#[test]
fn configuration_rejects_unknown_fields_duplicates_and_invalid_values() {
    let errors = [
        r#"{"contention_event": 1}"#,
        r#"{"contention_events": 1, "contention_events": 2}"#,
        r#"{"long_async_poll_nanos": 5000000}"#,
        r#"{"long_async_poll": 5000000}"#,
        r#"{"max_findings": -1}"#,
        r#"{"max_findings": 1.5}"#,
        r#"{"max_findings": "20"}"#,
    ]
    .map(|json| serde_json::from_str::<Config>(json).unwrap_err().to_string());
    snapshots::assert_debug_snapshot!("configuration_errors", errors);

    let invalid = "not a duration";
    let cause = invalid.parse::<jiff::SignedDuration>().unwrap_err();
    let error = serde_json::from_str::<Config>(r#"{"long_async_poll": "not a duration"}"#).unwrap_err();
    assert!(error.is_data());
    assert_eq!(error.to_string(), format!("{cause} at line 1 column 36"));
}

fn contention_model(events: u64) -> Model {
    let events = (0..events)
        .map(|index| {
            Event::new(
                ThreadId::new(7),
                EventSequence::new(index),
                EventKind::MutexContention,
                EventPayload::Object(ObjectId::new(11)),
            )
            .timestamp(EventTimestamp::from_ticks(index))
            .call_stack(vec![Address::new(9), Address::new(10), Address::new(20)])
        })
        .chain((0..50).map(|index| {
            Event::new(
                ThreadId::new(7),
                EventSequence::new(index + 1_000),
                EventKind::NotifyContention,
                EventPayload::Object(ObjectId::new(12)),
            )
            .timestamp(EventTimestamp::from_ticks(index + 1_000))
            .call_stack(vec![Address::new(20)])
        }))
        .collect::<Vec<_>>();
    Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.events = events;
            value
        };
        value.symbols = vec![
            {
                let mut value = Symbol::new(Address::new(10));
                value.name = Some("std::sync::mutex::lock".into());
                value
            },
            {
                let mut value = Symbol::new(Address::new(20));
                value.name = Some("app::lock".into());
                value.filename = Some("src/lib.rs".into());
                value.line = Some(42);
                value.column = Some(3);
                value
            },
        ];
        value
    })
    .unwrap()
}

fn io_event(kind: EventKind, operation: u64, outcome: IoOutcome) -> Event {
    Event::new(
        ThreadId::new(7),
        EventSequence::new(operation),
        kind,
        EventPayload::Io(
            IoEvent::new(
                IoOperationId::from_raw(operation).unwrap(),
                IoResourceId::from_raw(u64::MAX).unwrap(),
                IoResourceKind::File,
                outcome,
            )
            .requested_bytes(10)
            .buffer_len(10)
            .buffer_span_count(1),
        ),
    )
    .timestamp(EventTimestamp::from_ticks(operation))
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe hotspot analyzer threshold assertion is covered natively; other Miri tests in this target exercise Analyzer"
)]
fn built_in_contention_uses_retained_model_evidence_and_customer_thresholds() {
    let model = contention_model(49);
    assert!(Analyzer::default().analyze(&model).findings.is_empty());

    let config = Config {
        contention_events: 40,
        ..Config::default()
    };
    let report = Analyzer::new(config).analyze(&model);

    assert_eq!(report.findings.len(), 1);
    let finding = &report.findings[0];
    assert_eq!(finding.title, "Mutex contention");
    assert_eq!(finding.location, "app::lock (src/lib.rs:42)");
    assert_eq!(
        finding.evidence,
        "Contention events: 49; distinct recorded objects: 1; threads: 1; events without stacks: 0. Events on the busiest stack with an application symbol: 49."
    );
    assert_eq!(
        finding.explanation,
        "Counts show how often contention was recorded, not how long callers waited."
    );
    assert_eq!(
        finding.next_step,
        "Measure how long callers wait for this lock. Move unrelated work outside the locked section and compare wait time under the same load."
    );
    assert!(matches!(finding.source, Some(FindingSource::Stack(_))));
    assert_eq!(finding.source.as_ref().unwrap().label(), "Stack");
}

#[test]
fn contention_uses_numeric_objects_busiest_stacks_and_exact_severity_boundaries() {
    let events = (0..10)
        .map(|index| {
            Event::new(
                ThreadId::new(1 + index % 2),
                EventSequence::new(index),
                EventKind::MutexContention,
                EventPayload::Numeric(seismograph::recorder::event::NumericEvent::new(ObjectId::new(1 + index % 2)).value(99)),
            )
            .timestamp(EventTimestamp::from_ticks(index))
            .call_stack(vec![Address::new(if index < 3 { 1 } else { 2 })])
        })
        .collect();
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value.symbols = vec![
            {
                let mut value = Symbol::new(Address::new(1));
                value.name = Some("app::cold".into());
                value
            },
            {
                let mut value = Symbol::new(Address::new(2));
                value.name = Some("app::hot".into());
                value
            },
        ];
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        contention_events: 1,
        ..Config::default()
    })
    .analyze(&model);
    let [finding] = report.findings.as_slice() else {
        panic!("the contention group must produce one finding")
    };
    assert_eq!(finding.severity, Severity::High);
    assert_eq!(finding.location, "app::hot");
    assert_eq!(
        finding.evidence,
        "Contention events: 10; distinct recorded objects: 2; threads: 2; events without stacks: 0. Events on the busiest stack with an application symbol: 7."
    );
}

#[test]
fn contention_without_an_application_frame_uses_fallback_guidance() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                Event::new(
                    ThreadId::new(1),
                    EventSequence::new(1),
                    EventKind::MutexContention,
                    EventPayload::Object(ObjectId::new(1)),
                )
                .timestamp(EventTimestamp::from_ticks(1))
                .call_stack(vec![Address::new(1)]),
            ];
            value
        };
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(1));
            value.name = Some("std::sync::mutex::lock".into());
            value
        }];
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        contention_events: 1,
        ..Config::default()
    })
    .analyze(&model);
    let [finding] = report.findings.as_slice() else {
        panic!("the contention group must remain visible without an application frame")
    };
    assert_eq!(finding.severity, Severity::Medium);
    assert_eq!(finding.location, "No application frame identified");
    assert_eq!(
        finding.next_step,
        "Capture contention stacks with your application's symbols. Use the resulting call site to measure wait time before changing your code."
    );
}

#[test]
fn contention_high_severity_starts_at_ten_times_the_threshold() {
    let events = (0..9)
        .map(|index| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(index),
                EventKind::MutexContention,
                EventPayload::Object(ObjectId::new(1)),
            )
            .timestamp(EventTimestamp::from_ticks(index))
        })
        .collect();
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        contention_events: 1,
        ..Config::default()
    })
    .analyze(&model);
    assert_eq!(report.findings[0].severity, Severity::Medium);
}

#[test]
fn source_locations_preserve_recorded_paths_including_sensitive_directories() {
    let paths = [
        r"C:\private\checkout\crates\writer\src\lib.rs",
        "/private/checkout/crates/reader/src/lib.rs",
        "/private/first/src/shared.rs",
        r"\\private\crates\build-server\checkout\src\shared.rs",
        "relative/lib.rs",
    ];
    let events = (1..=u64::try_from(paths.len()).unwrap())
        .map(|id| allocation_event(id, 1 << 20, id))
        .collect();
    let symbols = paths
        .iter()
        .enumerate()
        .map(|(i, file)| {
            let mut value = Symbol::new(Address::new(u64::try_from(i).unwrap() + 1));
            value.filename = Some((*file).into());
            value.line = Some(12);
            value
        })
        .collect();
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value.symbols = symbols;
        value
    })
    .unwrap();
    let report = Analyzer::default().analyze(&model);
    let locations = report
        .findings
        .iter()
        .map(|finding| finding.location.clone())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        locations,
        paths
            .iter()
            .map(|path| format!("{path}:12"))
            .collect::<std::collections::BTreeSet<_>>()
    );
}

fn allocation_event(id: u64, size: u64, frame: u64) -> Event {
    Event::new(
        ThreadId::new(1),
        EventSequence::new(id),
        EventKind::Allocation,
        EventPayload::Allocation(
            Allocation::new(
                AllocationId::new(id),
                EventThreadId::new(1),
                HeapId::new(1),
                HeapKind::General,
                Address::new(id),
            )
            .size(size)
            .alignment(8),
        ),
    )
    .timestamp(EventTimestamp::from_ticks(id))
    .call_stack(vec![Address::new(frame)])
}

#[test]
fn repeated_large_allocations_report_traffic_separately_from_live_bytes() {
    let mut free = allocation_event(1, 1 << 29, 1);
    free.kind = EventKind::Deallocation;
    free.sequence = EventSequence::new(3);
    free.timestamp = EventTimestamp::from_ticks(3);
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![allocation_event(1, 1 << 29, 1), allocation_event(2, 1 << 29, 1), free];
            value
        };
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        high_allocation_count: 2,
        ..Config::default()
    })
    .analyze(&model);
    let [finding] = report.findings.as_slice() else {
        panic!("expected one combined allocation finding")
    };
    assert_eq!(finding.title, "Large repeated allocations");
    assert!(finding.evidence.contains("total allocated: 1.00 GiB; largest: 512.00 MiB"));
    assert!(finding.evidence.contains("no recorded free: 1 (512.00 MiB"));
    assert!(finding.next_step.contains("Capture allocation stacks with application symbols"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table-driven scenario verifies all allocation threshold, title, score, and severity combinations"
)]
#[cfg_attr(
    miri,
    ignore = "pure safe hotspot allocation-threshold boundary sweep is covered natively; other Miri tests in this target exercise Analyzer"
)]
fn allocation_thresholds_titles_severity_and_scores_use_exact_boundaries() {
    let analyze = |events, config| {
        let model = Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = events;
                value
            };
            value.symbols = vec![{
                let mut value = Symbol::new(Address::new(1));
                value.name = Some("app::allocate".into());
                value.filename = Some("src/allocate.rs".into());
                value.line = Some(9);
                value
            }];
            value
        })
        .unwrap();
        Analyzer::new(config).analyze(&model)
    };

    let report = analyze(
        vec![allocation_event(1, 1_024, 1)],
        Config {
            large_allocation_bytes: 1_024,
            very_large_allocation_bytes: 2_048,
            high_allocation_count: 10,
            high_allocated_bytes: 10_000,
            ..Config::default()
        },
    );
    let [large] = report.findings.as_slice() else {
        panic!("the exact large-allocation boundary must produce one finding")
    };
    assert_eq!(large.title, "Large allocation");
    assert_eq!(large.severity, Severity::Medium);
    assert_eq!(large.score, 1_024);
    assert_eq!(
        large.explanation,
        "Total bytes measure allocation traffic. A missing free does not prove a leak."
    );
    assert_eq!(
        large.next_step,
        "Check whether the largest buffer needs to be contiguous or can be reused. Compare allocation count and total bytes under the same workload."
    );

    let report = analyze(
        vec![allocation_event(1, 100, 1), allocation_event(2, 100, 1)],
        Config {
            large_allocation_bytes: 1_000,
            very_large_allocation_bytes: 2_000,
            high_allocation_count: 2,
            high_allocated_bytes: 200,
            ..Config::default()
        },
    );
    let [churn] = report.findings.as_slice() else {
        panic!("the exact churn boundaries must produce one finding")
    };
    assert_eq!(churn.title, "High allocation churn");
    assert_eq!(churn.severity, Severity::Medium);
    assert_eq!(churn.score, 200);
    assert_eq!(
        churn.next_step,
        "Test reusing buffers across iterations instead of allocating them on each pass. Compare allocation count and total bytes under the same workload."
    );

    let report = analyze(
        vec![allocation_event(1, 1_000, 1), allocation_event(2, 1_000, 1)],
        Config {
            large_allocation_bytes: 1_000,
            very_large_allocation_bytes: 10_000,
            high_allocation_count: 2,
            high_allocated_bytes: 500,
            ..Config::default()
        },
    );
    let [both] = report.findings.as_slice() else {
        panic!("large repeated allocations must produce one combined finding")
    };
    assert_eq!(both.title, "Large repeated allocations");
    assert_eq!(both.severity, Severity::High);
    assert_eq!(both.score, 2_000);
    assert_eq!(
        both.next_step,
        "Test reusing storage across iterations or processing the largest values in chunks. Compare allocation count and total bytes under the same workload."
    );

    let report = analyze(
        vec![allocation_event(1, 999, 1)],
        Config {
            large_allocation_bytes: 1_000,
            high_allocation_count: 2,
            high_allocated_bytes: 1_000,
            ..Config::default()
        },
    );
    assert!(report.findings.is_empty());

    for (count, size) in [(2, 99), (1, 200)] {
        let report = analyze(
            (0..count).map(|index| allocation_event(index + 1, size, 1)).collect(),
            Config {
                large_allocation_bytes: 10_000,
                very_large_allocation_bytes: 20_000,
                high_allocation_count: 2,
                high_allocated_bytes: 200,
                ..Config::default()
            },
        );
        assert!(report.findings.is_empty(), "count={count}, size={size}");
    }

    let report = analyze(
        vec![allocation_event(1, 2_048, 1)],
        Config {
            large_allocation_bytes: 1,
            very_large_allocation_bytes: 2_048,
            high_allocation_count: 10,
            high_allocated_bytes: 10_000,
            ..Config::default()
        },
    );
    assert_eq!(report.findings[0].severity, Severity::High);

    let report = analyze(
        (0..7).map(|index| allocation_event(index + 1, 50, 1)).collect(),
        Config {
            large_allocation_bytes: 10_000,
            very_large_allocation_bytes: 20_000,
            high_allocation_count: 7,
            high_allocated_bytes: 100,
            ..Config::default()
        },
    );
    assert_eq!(report.findings[0].severity, Severity::Medium);
}

#[test]
fn small_allocations_keep_byte_units() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![allocation_event(1, 999, 1)];
            value
        };
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        large_allocation_bytes: 1,
        very_large_allocation_bytes: u64::MAX,
        ..Config::default()
    })
    .analyze(&model);
    assert!(report.findings[0].evidence.contains("largest: 999 B"));
}

#[test]
fn missing_stacks_do_not_hide_contention_or_claim_a_call_site_for_all_events() {
    let make_event = |sequence, stack| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            EventKind::MutexContention,
            EventPayload::Object(ObjectId::new(8)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
        .call_stack(stack)
    };
    for attributed in [false, true] {
        let stack = if attributed {
            vec![Address::new(99), Address::new(20)]
        } else {
            Vec::new()
        };
        let model = Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = vec![make_event(1, vec![]), make_event(2, vec![]), make_event(3, stack)];
                value
            };
            value.symbols = vec![{
                let mut value = Symbol::new(Address::new(20));
                value.name = Some("app::lock".into());
                value
            }];
            value
        })
        .unwrap();
        let report = Analyzer::new(Config {
            contention_events: 3,
            ..Config::default()
        })
        .analyze(&model);
        let [finding] = report.findings.as_slice() else {
            panic!("expected one contention finding")
        };
        assert_eq!(finding.source.is_some(), attributed);
        if attributed {
            assert_eq!(finding.location, "app::lock");
            assert!(finding.evidence.contains("events without stacks: 2"));
            assert!(finding.evidence.contains("application symbol: 1"));
        } else {
            assert!(finding.evidence.contains("events without stacks: 3"));
            assert!(finding.next_step.contains("Capture contention stacks"));
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe filtered-model hotspot analysis is covered natively; other Miri tests in this target exercise Analyzer"
)]
fn analyzer_accepts_complete_and_filtered_models() {
    let model = contention_model(50);
    let filtered = model
        .filter(&Filter::parse("function:std::sync::mutex::lock", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    let config = Config {
        contention_events: 40,
        ..Config::default()
    };
    let analyzer = Analyzer::new(config);

    assert_eq!(model.capture().events().len(), 100);
    assert_eq!(filtered.capture().events().len(), 50);
    assert_eq!(analyzer.analyze(&model).findings.len(), 1);
    let filtered_report = analyzer.analyze(&filtered);
    assert_eq!(filtered_report.findings.len(), 1);
    assert_eq!(filtered_report.findings[0].title, "Mutex contention");
}

#[test]
fn analyzer_keeps_the_strongest_duplicate_and_distinct_evidence_at_the_same_site() {
    let mut different_evidence = finding(FindingKind::Allocation, "same", "same", 70);
    different_evidence.evidence = "a different stack contributed new evidence".into();
    let findings = vec![
        finding(FindingKind::Allocation, "same", "same", 100),
        finding(FindingKind::Contention, "between", "same", 90),
        finding(FindingKind::Allocation, "same", "same", 80),
        different_evidence,
        finding(FindingKind::LongAsyncPoll, "async", "same", 60),
    ];
    let report = Analyzer::custom(vec![Box::new(FixedAnalysis { findings })], Config::default()).analyze(&empty_model(0, 0));

    assert_eq!(
        report.findings.iter().map(|finding| finding.score).collect::<Vec<_>>(),
        [100, 90, 60, 70]
    );
    assert_eq!(report.omitted, 0);
}

#[test]
fn analyzer_sorts_unsorted_candidates_round_robins_kinds_and_preserves_sources() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![io_event(EventKind::IoReadFinished, 1, IoOutcome::Error)];
            value
        };
        value
    })
    .unwrap();
    let event_id = model.capture().events().iter().next().unwrap().id();
    let mut event = finding(FindingKind::IoFailures, "same", "same", 1);
    event.source = Some(FindingSource::Event(event_id));
    let findings = vec![
        finding(FindingKind::CacheMisses, "cache low", "z", 1),
        finding(FindingKind::Allocation, "allocation low", "z", 1),
        finding(FindingKind::CacheMisses, "cache high", "a", 9),
        finding(FindingKind::Allocation, "allocation high", "a", 10),
        event,
    ];
    let report = Analyzer::custom(
        vec![Box::new(FixedAnalysis { findings })],
        Config {
            max_category_findings: 10,
            max_findings: 3,
            ..Config::default()
        },
    )
    .analyze(&model);
    assert_eq!(
        report.findings.iter().map(|finding| finding.title.as_str()).collect::<Vec<_>>(),
        ["allocation high", "cache high", "same"]
    );
    assert!(matches!(report.findings[2].source, Some(FindingSource::Event(_))));
    assert_eq!(report.omitted, 2);
}

#[test]
fn analyzer_keeps_identical_findings_from_distinct_events() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![
                io_event(EventKind::IoReadFinished, 1, IoOutcome::Error),
                io_event(EventKind::IoReadFinished, 2, IoOutcome::Error),
            ];
            value
        };
        value
    })
    .unwrap();
    let findings = model
        .capture()
        .events()
        .iter()
        .map(|event| event.id())
        .map(|id| {
            let mut finding = finding(FindingKind::IoFailures, "same", "same", 1);
            finding.source = Some(FindingSource::Event(id));
            finding
        })
        .collect();
    let report = Analyzer::custom(vec![Box::new(FixedAnalysis { findings })], Config::default()).analyze(&model);
    assert_eq!(report.findings.len(), 2);
}

#[test]
fn analyzer_reports_capture_loss_from_the_model_summary() {
    let report = Analyzer::custom(Vec::new(), Config::default()).analyze(&empty_model(3, 2));
    assert_eq!(
        report.capture_warning.as_deref(),
        Some(
            "The recorder overwrote 2 of 3 accepted events (66.6%). Counts, timings, and percentages below describe only retained events."
        )
    );
}

#[test]
fn analyzer_applies_slow_poll_category_and_report_caps() {
    let slow = (0..7).map(|index| {
        finding(
            FindingKind::SlowTaskPoll,
            &format!("slow {index}"),
            &format!("slow {index}"),
            1_000 - index,
        )
    });
    let asynchronous = (0..5).map(|index| {
        finding(
            FindingKind::LongAsyncPoll,
            &format!("async {index}"),
            &format!("async {index}"),
            900 - index,
        )
    });
    let allocations = (0..10).map(|index| {
        finding(
            FindingKind::Allocation,
            &format!("allocation {index}"),
            &format!("allocation {index}"),
            800 - index,
        )
    });
    let cache = (0..10).map(|index| {
        finding(
            FindingKind::CacheMisses,
            &format!("cache {index}"),
            &format!("cache {index}"),
            700 - index,
        )
    });
    let findings = slow.chain(asynchronous).chain(allocations).chain(cache).collect();
    let config = Config {
        max_slow_poll_task_findings: 3,
        max_category_findings: 8,
        max_findings: 30,
        ..Config::default()
    };
    let report = Analyzer::custom(vec![Box::new(FixedAnalysis { findings })], config).analyze(&empty_model(0, 0));

    assert_eq!(report.findings.len(), 24);
    assert_eq!(report.omitted, 8);
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind.category() == Category::AsyncRuntime)
            .count(),
        8
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::SlowTaskPoll)
            .count(),
        3
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind.category() == Category::Allocation)
            .count(),
        8
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind.category() == Category::Cache)
            .count(),
        8
    );
}

#[test]
fn analyzer_enforces_category_caps_independently() {
    let findings = (0..10)
        .map(|index| {
            finding(
                FindingKind::Allocation,
                &format!("allocation {index}"),
                &format!("allocation {index}"),
                100 - index,
            )
        })
        .chain((0..10).map(|index| {
            finding(
                FindingKind::CacheMisses,
                &format!("cache {index}"),
                &format!("cache {index}"),
                100 - index,
            )
        }))
        .collect();
    let report = Analyzer::custom(
        vec![Box::new(FixedAnalysis { findings })],
        Config {
            max_category_findings: 4,
            ..Config::default()
        },
    )
    .analyze(&empty_model(0, 0));
    assert_eq!(report.findings.len(), 8);
    assert_eq!(report.omitted, 12);
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::Allocation)
            .count(),
        4
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::CacheMisses)
            .count(),
        4
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe cache/io event classification analysis is covered natively; other Miri tests in this target exercise Analyzer"
)]
fn standard_analyzer_separates_cache_lookup_results_and_io_cancellations_from_errors() {
    let mut events = Vec::new();
    events.extend((0..60).map(|index| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(index),
            EventKind::CacheMiss,
            EventPayload::Object(ObjectId::new(u64::MAX)),
        )
        .timestamp(EventTimestamp::from_ticks(index))
    }));
    events.extend((0..40).map(|index| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(index + 60),
            EventKind::CacheHit,
            EventPayload::Object(ObjectId::new(u64::MAX)),
        )
        .timestamp(EventTimestamp::from_ticks(index + 60))
    }));
    events.extend((0..2).map(|index| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(index + 100),
            EventKind::CacheGetError,
            EventPayload::Object(ObjectId::new(u64::MAX)),
        )
        .timestamp(EventTimestamp::from_ticks(index + 100))
    }));
    events.extend([
        io_event(EventKind::IoReadStarted, 1, IoOutcome::Pending),
        io_event(EventKind::IoReadFinished, 1, IoOutcome::Error),
        io_event(EventKind::IoWriteStarted, 2, IoOutcome::Pending),
        io_event(EventKind::IoWriteFinished, 2, IoOutcome::Canceled),
    ]);
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value
    })
    .unwrap();

    let report = Analyzer::default().analyze(&model);
    snapshots::assert_debug_snapshot!("io_cache_hotspots", report);
    let io = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::IoFailures)
        .unwrap();
    assert_eq!(
        io.evidence,
        "Failed finishes: 1; canceled finishes: 1. Read starts: 1; write starts: 1. Last failure: read operation #1 on thread #7."
    );
    assert!(matches!(io.source, Some(FindingSource::Event(_))));
    assert_eq!(io.source.as_ref().unwrap().label(), "Event");
    let errors = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::CacheErrors)
        .unwrap();
    assert_eq!(errors.evidence, "Error events: 2. Get error: 2.");
    let misses = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::CacheMisses)
        .unwrap();
    assert_eq!(misses.evidence, "Hits: 40; misses: 60 (60% of 100 hit/miss outcomes).");
}

#[test]
fn cache_analysis_requires_both_lookup_volume_and_miss_ratio_and_skips_empty_tiers() {
    let analyze = |events, cache_lookups, cache_miss_percent| {
        let model = Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = events;
                value
            };
            value
        })
        .unwrap();
        Analyzer::new(Config {
            cache_lookups,
            cache_miss_percent,
            ..Config::default()
        })
        .analyze(&model)
    };
    let cache = |tier, sequence, kind| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            kind,
            EventPayload::Object(ObjectId::new(tier)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
    };

    let report = analyze(
        vec![
            cache(0, 0, EventKind::CacheInserted),
            cache(1, 1, EventKind::CacheHit),
            cache(2, 2, EventKind::CacheHit),
            cache(2, 3, EventKind::CacheMiss),
            cache(3, 4, EventKind::CacheInserted),
        ],
        2,
        50,
    );
    assert!(!report.findings.iter().any(|finding| finding.kind == FindingKind::CacheErrors));
    let [misses] = report.findings.as_slice() else {
        panic!("the second tier must produce one miss-rate finding")
    };
    assert_eq!(misses.kind, FindingKind::CacheMisses);
    assert_eq!(misses.location, "primary cache tier 0x2");

    let below_volume = analyze(vec![cache(1, 1, EventKind::CacheHit), cache(1, 2, EventKind::CacheMiss)], 3, 50);
    assert!(below_volume.findings.is_empty());

    let below_ratio = analyze(
        vec![
            cache(1, 1, EventKind::CacheHit),
            cache(1, 2, EventKind::CacheHit),
            cache(1, 3, EventKind::CacheMiss),
        ],
        3,
        34,
    );
    assert!(below_ratio.findings.is_empty());
}

#[test]
fn io_failure_evidence_identifies_write_operations() {
    let mut finish = io_event(EventKind::IoWriteFinished, 1, IoOutcome::Error);
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![io_event(EventKind::IoWriteStarted, 1, IoOutcome::Pending), {
                finish.timestamp = EventTimestamp::from_ticks(2);
                finish
            }];
            value
        };
        value
    })
    .unwrap();
    let report = Analyzer::default().analyze(&model);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::IoFailures)
        .unwrap();
    assert!(finding.evidence.contains("Last failure: write operation #1"));
}

#[test]
fn io_failure_analysis_survives_operation_resource_reassignment() {
    let mut failure = io_event(EventKind::IoReadFinished, 1, IoOutcome::Error);
    let mut reassigned = io_event(EventKind::IoWriteStarted, 1, IoOutcome::Pending);
    let EventPayload::Io(failure_payload) = &mut failure.payload else {
        unreachable!("the fixture creates I/O payloads")
    };
    failure_payload.resource_id = IoResourceId::from_raw(1).unwrap();
    let EventPayload::Io(reassigned_payload) = &mut reassigned.payload else {
        unreachable!("the fixture creates I/O payloads")
    };
    reassigned_payload.resource_id = IoResourceId::from_raw(2).unwrap();
    reassigned.sequence = EventSequence::new(2);
    reassigned.timestamp = EventTimestamp::from_ticks(2);
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![failure, reassigned];
            value
        };
        value
    })
    .unwrap();

    let report = Analyzer::default().analyze(&model);

    let [finding] = report.findings.as_slice() else {
        panic!("expected one retained failure finding")
    };
    assert_eq!(finding.location, "File resource #1");
    assert!(finding.evidence.contains("Last failure: read operation #1"));
}

#[test]
fn io_failure_analysis_reports_the_latest_timestamp_not_the_latest_source_record() {
    let mut newer = io_event(EventKind::IoReadFinished, 1, IoOutcome::Error);
    newer.timestamp = EventTimestamp::from_ticks(100);
    let mut older = io_event(EventKind::IoWriteFinished, 2, IoOutcome::Error);
    older.timestamp = EventTimestamp::from_ticks(50);
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = vec![newer, older];
            value
        };
        value
    })
    .unwrap();

    let report = Analyzer::default().analyze(&model);

    let finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::IoFailures)
        .unwrap();
    assert!(finding.evidence.contains("Last failure: read operation #1"));
}

#[test]
fn detector_specific_contention_advice_and_zero_lookup_caches_remain_distinct() {
    let mut events = Vec::new();
    events.push(
        Event::new(
            ThreadId::new(1),
            EventSequence::new(1),
            EventKind::CacheInserted,
            EventPayload::Object(ObjectId::new(1)),
        )
        .timestamp(EventTimestamp::from_ticks(1)),
    );
    for (offset, kind, payload) in [
        (
            10,
            EventKind::ChannelSendContention,
            EventPayload::Numeric(seismograph::recorder::event::NumericEvent::new(ObjectId::new(2))),
        ),
        (
            20,
            EventKind::OnceContention,
            EventPayload::Runtime(RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(1)),
        ),
    ] {
        events.push(
            Event::new(ThreadId::new(1), EventSequence::new(offset), kind, payload)
                .timestamp(EventTimestamp::from_ticks(offset))
                .call_stack(vec![Address::new(1)]),
        );
    }
    events.extend((0..10).map(|offset| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(30 + offset),
            EventKind::MutexContention,
            EventPayload::Object(ObjectId::new(3)),
        )
        .timestamp(EventTimestamp::from_ticks(30 + offset))
        .call_stack(vec![Address::new(1)])
    }));
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.events = events;
            value
        };
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(1));
            value.name = Some("app::wait".into());
            value
        }];
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        contention_events: 1,
        cache_lookups: 1,
        ..Config::default()
    })
    .analyze(&model);
    let advice = |title| report.findings.iter().find(|finding| finding.title == title).unwrap();
    assert!(advice("Channel send contention").next_step.contains("consumer throughput"));
    assert!(advice("Once initialization contention").next_step.contains("initialization"));
    assert_eq!(advice("Mutex contention").severity, Severity::High);
    assert!(!report.findings.iter().any(|finding| finding.kind == FindingKind::CacheMisses));
}

#[test]
fn blocking_execution_without_spawn_omits_queue_time_finding() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = vec![
                runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [2, 0]),
                runtime_event(2, 10, EventKind::BlockingTaskStarted, Some(1), 7, 2, [0, 0]),
                runtime_event(3, 300_000_010, EventKind::BlockingTaskCompleted, Some(1), 7, 2, [300_000_000, 0]),
            ];
            value
        };
        value.sources = vec![runtime_source(&[2])];
        value
    })
    .unwrap();

    let report = Analyzer::default().analyze(&model);
    assert!(!report.findings.iter().any(|finding| finding.kind == FindingKind::BlockingQueue));
}

#[test]
fn submicrosecond_runtime_samples_and_short_blocking_work_use_precise_advice() {
    let mut events = vec![runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0])];
    let mut sequence = 2;
    let mut timestamp = 1;
    for task in 1..=3 {
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollStarted,
            Some(1),
            task,
            1,
            [5_000, 0],
        ));
        sequence += 1;
        timestamp += 500;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            task,
            1,
            [500, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    for task in 10..13 {
        let mut spawned = runtime_event(sequence, timestamp, EventKind::BlockingTaskSpawned, Some(1), task, 2, [0, 0]);
        spawned.call_stack.clear();
        events.push(spawned);
        sequence += 1;
        timestamp += 60_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::BlockingTaskStarted,
            Some(1),
            task,
            2,
            [0, 0],
        ));
        sequence += 1;
        timestamp += 10_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::BlockingTaskCompleted,
            Some(1),
            task,
            2,
            [10_000_000, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = events;
            value
        };
        value.sources = vec![runtime_source(&[1, 2])];
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        long_async_poll: jiff::SignedDuration::from_nanos(1),
        very_long_async_poll: jiff::SignedDuration::from_nanos(1_000_000),
        ..Config::default()
    })
    .analyze(&model);
    snapshots::assert_debug_snapshot!("runtime_precision_hotspots", report);
    let poll = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongAsyncPoll)
        .unwrap();
    assert!(poll.evidence.contains("500ns"));
    let scheduling = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongPollDelay)
        .unwrap_or_else(|| panic!("missing scheduling finding: {:#?}", report.findings));
    assert!(scheduling.evidence.contains("5µs"));
    let blocking = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::BlockingQueue)
        .unwrap();
    assert_eq!(blocking.severity, Severity::Medium);
    assert!(!blocking.next_step.contains("long blocking calls"));
}

fn runtime_event(
    sequence: u64,
    timestamp: u64,
    kind: EventKind,
    worker: Option<u64>,
    task: u64,
    descriptor: u64,
    values: [u64; 2],
) -> Event {
    let [value_0, value_1] = values;
    let event = Event::new(
        ThreadId::new(worker.unwrap_or(1)),
        EventSequence::new(sequence),
        kind,
        RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
            .subject_id(task)
            .value_0(value_0)
            .value_1(value_1),
    )
    .timestamp(EventTimestamp::from_ticks(timestamp))
    .call_stack(vec![Address::new(100)]);
    if descriptor != 0 {
        event.location(Location::new(format!("src/task{descriptor}.rs"), 7, 3))
    } else {
        event
    }
}

fn runtime_source(_descriptors: &[u64]) -> SourceSnapshot {
    let data = seismograph_runtime::snapshot::encode(&seismograph_runtime::snapshot::Snapshot::new()).unwrap();
    SourceSnapshot::new(
        seismograph_runtime::snapshot::source::ID,
        "runtime",
        seismograph_runtime::snapshot::source::SCHEMA_VERSION,
    )
    .data(data)
}

#[test]
fn async_sites_pool_samples_across_workers_without_counting_a_migrating_task_twice() {
    let mut events = Vec::new();
    let mut sequences = [0; 2];
    let mut timestamp = 0;
    for (worker, sequence) in [1, 2].into_iter().zip(&mut sequences) {
        *sequence += 1;
        events.push(runtime_event(
            *sequence,
            timestamp,
            EventKind::WorkerStarted,
            Some(worker),
            worker,
            0,
            [1, 0],
        ));
    }
    for (worker, task, duration) in [(1, 10, 2_000_000), (2, 10, 15_000_000), (2, 11, 16_000_000), (2, 12, 100_000)] {
        let sequence = &mut sequences[usize::try_from(worker - 1).unwrap()];
        timestamp += 1;
        *sequence += 1;
        events.push(runtime_event(
            *sequence,
            timestamp,
            EventKind::TaskPollStarted,
            Some(worker),
            task,
            1,
            [0, 0],
        ));
        timestamp += duration;
        *sequence += 1;
        events.push(runtime_event(
            *sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(worker),
            task,
            1,
            [duration, 0],
        ));
    }
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = events;
            value
        };
        value.sources = vec![runtime_source(&[1])];
        value
    })
    .unwrap();
    let report = Analyzer::default().analyze(&model);
    let evidence = |kind| {
        report
            .findings
            .iter()
            .filter(|finding| finding.kind == kind)
            .map(|finding| finding.evidence.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        evidence(FindingKind::LongAsyncPoll),
        ["Recorded poll durations: 4; mean 8.28ms; longest 16ms."]
    );
    assert_eq!(
        evidence(FindingKind::SlowTaskPoll),
        ["2 of 3 tasks exceeded the 10% slow-poll threshold. In those tasks, 3 of 3 polls exceeded 500µs; longest 16ms."]
    );
}

fn async_runtime_events() -> (Vec<Event>, u64, u64) {
    let mut events = vec![runtime_event(
        1,
        0,
        EventKind::WorkerStarted,
        Some(1),
        1,
        0,
        [1, u64::from(u32::MAX)],
    )];
    let mut sequence = 2_u64;
    let mut timestamp = 1_u64;
    events.push(runtime_event(sequence, timestamp, EventKind::TaskSpawned, None, 10, 1, [0, 0]));
    sequence += 1;
    for duration in [10_000_000, 20_000_000, 30_000_000] {
        events.push(runtime_event(sequence, timestamp, EventKind::TaskReady, None, 10, 1, [0, 0]));
        sequence += 1;
        timestamp += 50_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollStarted,
            Some(1),
            10,
            1,
            [0, 0],
        ));
        sequence += 1;
        timestamp += duration;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            10,
            1,
            [duration, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    for _ in 0..7 {
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollStarted,
            Some(1),
            10,
            1,
            [0, 0],
        ));
        sequence += 1;
        timestamp += 600_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            10,
            1,
            [600_000, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }

    (events, sequence, timestamp)
}

fn runtime_hotspot_model() -> Model {
    let (mut events, mut sequence, mut timestamp) = async_runtime_events();
    events.push(runtime_event(
        sequence,
        timestamp,
        EventKind::WorkerStarted,
        Some(2),
        2,
        0,
        [2, u64::from(u32::MAX)],
    ));
    sequence += 1;
    timestamp += 1;
    for task in 20..23 {
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::BlockingTaskSpawned,
            Some(2),
            task,
            2,
            [0, 0],
        ));
        sequence += 1;
        timestamp += 90_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::BlockingTaskStarted,
            Some(2),
            task,
            2,
            [0, 0],
        ));
        sequence += 1;
        timestamp += 1_200_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::BlockingTaskCompleted,
            Some(2),
            task,
            2,
            [1_200_000_000, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = events;
            value
        };
        value.sources = vec![runtime_source(&[1, 2])];
        value.symbols = vec![{
            let mut value = Symbol::new(Address::new(100));
            value.name = Some("app::spawn".into());
            value.filename = Some("src/spawn.rs".into());
            value.line = Some(5);
            value.column = Some(2);
            value
        }];
        value
    })
    .unwrap()
}

#[test]
fn runtime_samples_fill_missing_stack_attribution_but_keep_the_first_equal_stack() {
    let mut events = vec![runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0])];
    let mut sequence = 2;
    let mut timestamp = 1;
    for task in 1..=3 {
        let mut spawned = runtime_event(sequence, timestamp, EventKind::TaskSpawned, None, task, 1, [0, 0]);
        sequence += 1;
        timestamp += 1;
        let mut start = runtime_event(sequence, timestamp, EventKind::TaskPollStarted, Some(1), task, 1, [0, 0]);
        sequence += 1;
        timestamp += 10_000_000;
        let mut finish = runtime_event(sequence, timestamp, EventKind::TaskPollFinished, Some(1), task, 1, [10_000_000, 0]);
        sequence += 1;
        timestamp += 1;
        if task == 1 {
            spawned.call_stack.clear();
            start.call_stack.clear();
            finish.call_stack.clear();
        } else if task == 3 {
            spawned.call_stack = vec![Address::new(101)];
            start.call_stack = vec![Address::new(101)];
            finish.call_stack = vec![Address::new(101)];
        }
        events.extend([spawned, start, finish]);
    }
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = events;
            value
        };
        value.sources = vec![runtime_source(&[1])];
        value
    })
    .unwrap();
    let report = Analyzer::new(Config {
        long_async_poll: jiff::SignedDuration::from_millis(1),
        very_long_async_poll: jiff::SignedDuration::from_millis(10),
        ..Config::default()
    })
    .analyze(&model);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongAsyncPoll)
        .unwrap();
    let Some(FindingSource::Stack(stack)) = &finding.source else {
        panic!("the equal-duration samples must retain stack attribution")
    };
    assert_eq!(model.capture().stack(stack), Some(&[Address::new(100)][..]));
}

#[test]
fn slow_poll_classification_is_strict_at_the_duration_boundary() {
    let mut events = vec![runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0])];
    let mut sequence = 2;
    let mut timestamp = 1;
    for _ in 0..3 {
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollStarted,
            Some(1),
            1,
            1,
            [0, 0],
        ));
        sequence += 1;
        timestamp += 500_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            1,
            1,
            [500_000, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = events;
            value
        };
        value.sources = vec![runtime_source(&[1])];
        value
    })
    .unwrap();
    assert!(
        !Analyzer::default()
            .analyze(&model)
            .findings
            .iter()
            .any(|finding| finding.kind == FindingKind::SlowTaskPoll)
    );
}

#[test]
fn recorded_locations_attribute_contention_and_allocation_findings_without_backtraces() {
    let quieter_site = Location::new("src/alpha.rs", 1, 1);
    let lock_site = Location::new("src/worker.rs", 42, 9);
    let alloc_site = Location::new("src/buffer.rs", 18, 5);
    let contention_count = Config::default().contention_events;
    let mut events = vec![
        Event::new(
            ThreadId::new(1),
            EventSequence::new(1),
            EventKind::MutexContention,
            ObjectId::new(7),
        )
        .timestamp(EventTimestamp::from_ticks(1))
        .location(quieter_site),
    ];
    events.extend((2..=contention_count + 1).map(|sequence| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(sequence),
            EventKind::MutexContention,
            ObjectId::new(7),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
        .location(lock_site.clone())
    }));
    let alloc_seq = contention_count + 2;
    events.push(
        Event::new(
            ThreadId::new(1),
            EventSequence::new(alloc_seq),
            EventKind::Allocation,
            Allocation::new(
                AllocationId::new(1),
                EventThreadId::new(1),
                HeapId::new(1),
                HeapKind::General,
                Address::new(0x1000),
            )
            .size(8 * 1024 * 1024)
            .alignment(8),
        )
        .timestamp(EventTimestamp::from_ticks(alloc_seq))
        .location(alloc_site.clone()),
    );
    let model = Model::from_snapshot(
        DecodedSnapshot::new().events(
            Events::new()
                .clock(seismograph::recorder::event::EventClock::CURRENT)
                .total_events(u64::try_from(events.len()).unwrap())
                .events(events),
        ),
    )
    .unwrap();

    let mutex_hotspots = model
        .primitives()
        .family(seismograph_model::operations::Family::Mutex)
        .unwrap()
        .operations()[0]
        .hotspots();
    assert_eq!(mutex_hotspots.len(), 2);
    assert!(
        mutex_hotspots
            .iter()
            .any(|hotspot| hotspot.call_site().location() == Some(&lock_site))
    );
    assert_eq!(
        model.allocations().records().next().unwrap().call_site().location(),
        Some(&alloc_site)
    );
    assert_eq!(model.allocations().hotspots()[0].call_site().location(), Some(&alloc_site));
    assert_eq!(
        model.capture().events().iter().nth(1).unwrap().call_site().location(),
        Some(&lock_site)
    );

    let report = Analyzer::default().analyze(&model);
    let contention = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::Contention)
        .unwrap();
    assert_eq!(contention.location, "src/worker.rs:42:9");
    assert_eq!(contention.source, None);
    let total_contention_events = contention_count + 1;
    assert_eq!(
        contention.evidence,
        format!(
            "Contention events: {total_contention_events}; distinct recorded objects: 1; threads: 1; events without stacks: {total_contention_events}. Events at the busiest recorded location: {contention_count}."
        )
    );

    let allocation = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::Allocation)
        .unwrap();
    assert_eq!(allocation.location, "src/buffer.rs:18:5");
}

#[test]
fn unified_call_site_prefers_stack_merges_location_and_keeps_contention_source_paired() {
    let lock_site = Location::new("src/lock.rs", 21, 5);
    let alloc_site = Location::new("src/alloc.rs", 34, 9);
    let contention = |thread, seq, ticks| {
        Event::new(
            ThreadId::new(thread),
            EventSequence::new(seq),
            EventKind::MutexContention,
            ObjectId::new(9),
        )
        .timestamp(EventTimestamp::from_ticks(ticks))
        .call_stack(vec![Address::new(0x10)])
    };
    let alloc = |id, seq, addr| {
        Event::new(
            ThreadId::new(1),
            EventSequence::new(seq),
            EventKind::Allocation,
            Allocation::new(
                AllocationId::new(id),
                EventThreadId::new(1),
                HeapId::new(1),
                HeapKind::General,
                Address::new(addr),
            )
            .size(64)
            .alignment(8),
        )
        .timestamp(EventTimestamp::from_ticks(seq))
        .call_stack(vec![Address::new(0x20)])
    };
    let model = Model::from_snapshot(DecodedSnapshot::new().events(Events::new().events(vec![
        contention(1, 1, 1),
        contention(1, 2, 2).location(lock_site.clone()),
        contention(2, 1, 3),
        alloc(1, 3, 0x1000),
        alloc(2, 4, 0x2000).location(alloc_site.clone()),
    ])))
    .unwrap();

    let primitive_hotspots = model
        .primitives()
        .family(seismograph_model::operations::Family::Mutex)
        .unwrap()
        .operations()[0]
        .hotspots();
    assert_eq!(primitive_hotspots.len(), 1);
    assert_eq!(primitive_hotspots[0].events(), 3);
    assert_eq!(primitive_hotspots[0].call_site().kind(), seismograph_model::CallSiteKind::Stack);
    assert_eq!(primitive_hotspots[0].call_site().location(), Some(&lock_site));

    let alloc_hotspots = model.allocations().hotspots();
    assert_eq!(alloc_hotspots.len(), 1);
    assert_eq!(alloc_hotspots[0].allocations(), 2);
    assert_eq!(alloc_hotspots[0].call_site().location(), Some(&alloc_site));

    let thread_stacks = model
        .threads()
        .get(ThreadId::new(1))
        .unwrap()
        .operations()
        .iter()
        .find(|operation| operation.operation() == seismograph_model::operations::Operation::MutexContention)
        .unwrap()
        .participants()
        .iter()
        .find(|participant| participant.thread_id() == ThreadId::new(2))
        .unwrap()
        .objects()[0]
        .own_stacks();
    assert_eq!(thread_stacks.len(), 1);
    assert_eq!(thread_stacks[0].events(), 2);
    assert_eq!(thread_stacks[0].call_site().location(), Some(&lock_site));

    let report = Analyzer::new(Config {
        contention_events: 1,
        ..Config::default()
    })
    .analyze(&model);
    let contention_finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::Contention)
        .unwrap();
    assert_eq!(contention_finding.location, "src/lock.rs:21:5");
    assert_eq!(
        contention_finding.evidence,
        "Contention events: 3; distinct recorded objects: 1; threads: 2; events without stacks: 0. Events on the busiest stack with a recorded location: 3 (representative location: src/lock.rs:21:5)."
    );
    assert_eq!(
        contention_finding.source,
        primitive_hotspots[0].call_site().stack_id().map(FindingSource::Stack)
    );
}

#[test]
fn io_cache_and_runtime_expose_unified_call_site() {
    let io_site = Location::new("src/io.rs", 12, 3);
    let cache_site = Location::new("src/cache.rs", 44, 7);
    let task_site = Location::new("src/task.rs", 8, 1);
    let model = Model::from_snapshot(
        DecodedSnapshot::new().events(
            Events::new()
                .recording(Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled()))
                .events(vec![
                    io_event(EventKind::IoReadFinished, 1, IoOutcome::Success).location(io_site.clone()),
                    Event::new(ThreadId::new(1), EventSequence::new(6), EventKind::CacheHit, ObjectId::new(3))
                        .timestamp(EventTimestamp::from_ticks(6))
                        .location(cache_site.clone()),
                    Event::new(
                        ThreadId::new(1),
                        EventSequence::new(7),
                        EventKind::TaskSpawned,
                        RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(5),
                    )
                    .timestamp(EventTimestamp::from_ticks(7))
                    .call_stack(vec![Address::new(0x30)])
                    .location(task_site.clone()),
                ]),
        ),
    )
    .unwrap();

    assert_eq!(
        model
            .io()
            .operation(IoOperationId::from_raw(1).unwrap())
            .unwrap()
            .call_site()
            .location(),
        Some(&io_site)
    );
    let cache_op = &model.cache().tiers()[0].operations()[0];
    assert_eq!(cache_op.call_site().location(), Some(&cache_site));
    let runtime_task = model.runtime().runtimes()[0].tasks().next().unwrap();
    assert_eq!(runtime_task.call_site().kind(), seismograph_model::CallSiteKind::Stack);
    assert_eq!(runtime_task.call_site().location(), Some(&task_site));
}

#[test]
fn runtime_findings_fall_back_to_runtime_and_task_id_without_recorded_location() {
    let mut events = vec![runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0])];
    let mut sequence = 2;
    let mut timestamp = 1;
    for _ in 0..3 {
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollStarted,
            Some(1),
            10,
            0,
            [0, 0],
        ));
        sequence += 1;
        timestamp += 15_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            10,
            0,
            [15_000_000, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    let model = Model::from_snapshot(
        DecodedSnapshot::new()
            .events(
                Events::new()
                    .recording(Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled()))
                    .events(events),
            )
            .sources(vec![runtime_source(&[])]),
    )
    .unwrap();
    let report = Analyzer::default().analyze(&model);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongAsyncPoll)
        .unwrap();
    assert_eq!(finding.location, "runtime #1 task #10");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe slow-poll severity threshold sweep is covered natively; other Miri tests in this target exercise Analyzer"
)]
fn slow_poll_severity_requires_both_half_the_polls_and_a_long_duration() {
    let severity = |durations: &[u64]| {
        let mut events = vec![runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0])];
        let mut sequence = 2;
        let mut timestamp = 1;
        for &duration in durations {
            events.push(runtime_event(
                sequence,
                timestamp,
                EventKind::TaskPollStarted,
                Some(1),
                1,
                1,
                [0, 0],
            ));
            sequence += 1;
            timestamp += duration;
            events.push(runtime_event(
                sequence,
                timestamp,
                EventKind::TaskPollFinished,
                Some(1),
                1,
                1,
                [duration, 0],
            ));
            sequence += 1;
            timestamp += 1;
        }
        let model = Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
                value.events = events;
                value
            };
            value.sources = vec![runtime_source(&[1])];
            value
        })
        .unwrap();
        Analyzer::default()
            .analyze(&model)
            .findings
            .into_iter()
            .find(|finding| finding.kind == FindingKind::SlowTaskPoll)
            .unwrap()
            .severity
    };

    let mut exact = vec![10_000_000; 5];
    exact.extend([100_000; 5]);
    assert_eq!(severity(&exact), Severity::High);

    let mut below_half = vec![10_000_000; 4];
    below_half.extend([100_000; 6]);
    assert_eq!(severity(&below_half), Severity::Medium);

    let mut short = vec![1_000_000; 5];
    short.extend([100_000; 5]);
    assert_eq!(severity(&short), Severity::Medium);
}

#[test]
fn initial_only_tasks_do_not_inflate_slow_poll_task_counts() {
    let mut events = vec![
        runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0]),
        runtime_event(1, 0, EventKind::WorkerStarted, Some(2), 2, 0, [1, 0]),
        runtime_event(2, 1, EventKind::TaskSpawned, Some(2), 7, 1, [0, 0]),
        runtime_event(3, 60_000_001, EventKind::TaskPollStarted, Some(2), 7, 1, [0, 0]),
    ];
    let mut sequence = 2;
    let mut timestamp = 60_000_001;
    for _ in 0..3 {
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollStarted,
            Some(1),
            8,
            1,
            [0, 0],
        ));
        sequence += 1;
        timestamp += 1_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            8,
            1,
            [1_000_000, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = events;
            value
        };
        value.sources = vec![runtime_source(&[1])];
        value
    })
    .unwrap();
    let report = Analyzer::default().analyze(&model);
    let slow = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::SlowTaskPoll)
        .unwrap();
    assert!(slow.evidence.starts_with("1 of 1 tasks exceeded"));
}

#[test]
fn queue_times_are_reported_without_completed_polls() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = vec![
                runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0]),
                runtime_event(2, 1, EventKind::TaskSpawned, None, 7, 1, [0, 0]),
                runtime_event(3, 60_000_001, EventKind::TaskPollStarted, Some(1), 7, 1, [0, 1]),
            ];
            value
        };
        value.sources = vec![runtime_source(&[1])];
        value
    })
    .unwrap();
    let report = Analyzer::default().analyze(&model);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongPollDelay)
        .unwrap();
    assert_eq!(finding.evidence, "Recorded queue times: 1; mean 60ms; longest 60ms.");
    assert!(matches!(finding.source, Some(FindingSource::Stack(_))));

    let permissive = Analyzer::new(Config {
        long_async_poll: jiff::SignedDuration::from_nanos(-1),
        very_long_async_poll: jiff::SignedDuration::from_nanos(-1),
        ..Config::default()
    })
    .analyze(&model);
    assert!(!permissive.findings.iter().any(|finding| finding.kind == FindingKind::LongAsyncPoll));
}

fn equal_delay_model(ready_stack: Option<u64>) -> Model {
    let mut spawned_initial = runtime_event(2, 1, EventKind::TaskSpawned, Some(2), 7, 1, [0, 0]);
    spawned_initial.call_stack = vec![Address::new(100)];
    let mut first_poll = runtime_event(3, 60_000_001, EventKind::TaskPollStarted, Some(2), 7, 1, [0, 1]);
    first_poll.call_stack = vec![Address::new(100)];
    let mut spawned_ready = runtime_event(2, 60_000_002, EventKind::TaskSpawned, Some(1), 8, 1, [0, 0]);
    let mut ready = runtime_event(3, 60_000_100, EventKind::TaskReady, Some(1), 8, 1, [0, 0]);
    let mut poll_started = runtime_event(4, 120_000_100, EventKind::TaskPollStarted, Some(1), 8, 1, [60_000_000, 0]);
    let mut poll_finished = runtime_event(5, 120_001_100, EventKind::TaskPollFinished, Some(1), 8, 1, [1_000, 0]);
    for event in [&mut spawned_ready, &mut ready, &mut poll_started, &mut poll_finished] {
        event.call_stack = ready_stack.map_or_else(Vec::new, |address| vec![Address::new(address)]);
    }
    Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = vec![
                runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [1, 0]),
                runtime_event(1, 0, EventKind::WorkerStarted, Some(2), 2, 0, [1, 0]),
                spawned_initial,
                first_poll,
                spawned_ready,
                ready,
                poll_started,
                poll_finished,
            ];
            value
        };
        value.sources = vec![runtime_source(&[1])];
        value
    })
    .unwrap()
}

fn scheduling_source_stack(model: &Model) -> Option<&[Address]> {
    let report = Analyzer::default().analyze(model);
    let finding = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongPollDelay)
        .unwrap();
    assert!(finding.evidence.contains("queue times"));
    assert!(finding.evidence.contains("ready-to-poll delays"));
    let Some(FindingSource::Stack(stack)) = &finding.source else {
        return None;
    };
    model.capture().stack(stack)
}

#[test]
fn equal_delays_prefer_an_attributed_initial_wait_over_an_unattributed_ready_delay() {
    let model = equal_delay_model(None);
    assert_eq!(scheduling_source_stack(&model), Some(&[Address::new(100)][..]));
}

#[test]
fn equal_attributed_delays_prefer_the_ready_delay_stack() {
    let model = equal_delay_model(Some(101));
    assert_eq!(scheduling_source_stack(&model), Some(&[Address::new(101)][..]));
}

#[test]
fn blocking_severity_uses_exact_queue_and_execution_boundaries() {
    let severity = |queue: u64, execution: u64| {
        let mut events = vec![runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, [2, 0])];
        let mut sequence = 2;
        let mut timestamp = 1;
        for task in 1..=3 {
            events.push(runtime_event(
                sequence,
                timestamp,
                EventKind::BlockingTaskSpawned,
                Some(1),
                task,
                2,
                [0, 0],
            ));
            sequence += 1;
            timestamp += queue;
            events.push(runtime_event(
                sequence,
                timestamp,
                EventKind::BlockingTaskStarted,
                Some(1),
                task,
                2,
                [0, 0],
            ));
            sequence += 1;
            timestamp += execution;
            events.push(runtime_event(
                sequence,
                timestamp,
                EventKind::BlockingTaskCompleted,
                Some(1),
                task,
                2,
                [execution, 0],
            ));
            sequence += 1;
            timestamp += 1;
        }
        let model = Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
                value.events = events;
                value
            };
            value.sources = vec![runtime_source(&[2])];
            value
        })
        .unwrap();
        Analyzer::default()
            .analyze(&model)
            .findings
            .into_iter()
            .find(|finding| finding.kind == FindingKind::BlockingQueue)
            .unwrap()
            .severity
    };
    assert_eq!(severity(500_000_000, 999_000_000), Severity::High);
    assert_eq!(severity(50_000_000, 1_000_000_000), Severity::High);
}

#[test]
fn runtime_analysis_ignores_tasks_without_analyzable_samples() {
    let model = Model::from_snapshot({
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = vec![
                runtime_event(1, 1, EventKind::InstanceRelocated, None, 1, 0, [0, 0]),
                runtime_event(2, 2, EventKind::BlockingTaskSpawned, None, 2, 0, [0, 0]),
            ];
            value
        };
        value
    })
    .unwrap();

    let report = Analyzer::default().analyze(&model);

    assert!(report.findings.iter().all(|finding| {
        !matches!(
            finding.kind,
            FindingKind::SlowTaskPoll | FindingKind::LongAsyncPoll | FindingKind::LongPollDelay | FindingKind::BlockingQueue
        )
    }));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "pure safe runtime hotspot snapshot assertion is covered natively; other Miri tests in this target exercise Analyzer"
)]
fn standard_analyzer_includes_async_and_blocking_runtime_categories() {
    let model = runtime_hotspot_model();
    let report = Analyzer::default().analyze(&model);
    snapshots::assert_debug_snapshot!("runtime_hotspots", report);
    for kind in [
        FindingKind::SlowTaskPoll,
        FindingKind::LongAsyncPoll,
        FindingKind::LongPollDelay,
        FindingKind::BlockingQueue,
    ] {
        assert!(report.findings.iter().any(|finding| finding.kind == kind), "{kind:?}");
    }
    let advice = |kind| &report.findings.iter().find(|finding| finding.kind == kind).unwrap().next_step;
    assert!(advice(FindingKind::LongPollDelay).contains("more async workers"));
    assert!(advice(FindingKind::BlockingQueue).contains("more blocking workers"));
    assert!(
        report
            .findings
            .iter()
            .filter(|finding| {
                matches!(
                    finding.kind,
                    FindingKind::SlowTaskPoll | FindingKind::LongAsyncPoll | FindingKind::LongPollDelay | FindingKind::BlockingQueue
                )
            })
            .all(|finding| finding.location.starts_with("src/task"))
    );

    let config = serde_json::from_str(
        r#"{
            "long_async_poll": "1h",
            "very_long_async_poll": "2h",
            "slow_task_poll": "1h",
            "long_blocking_queue": "1h",
            "very_long_blocking_queue": "2h"
        }"#,
    )
    .unwrap();
    assert!(Analyzer::new(config).analyze(&model).findings.is_empty());
}
