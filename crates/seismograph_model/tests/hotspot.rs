// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public hotspot analysis and report contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod snapshots;

use seismograph::recorder::Policies;
use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TypeDescriptorId, WorkerId};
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
    Model::from_snapshot(DecodedSnapshot {
        events: Events {
            total_events,
            lost_events,
            ..Events::default()
        },
        ..DecodedSnapshot::default()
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
        .map(|index| Event {
            thread_id: ThreadId::new(7),
            sequence: EventSequence::new(index),
            timestamp: EventTimestamp::from_ticks(index),
            kind: EventKind::MutexContention,
            payload: EventPayload::Object(ObjectId::new(11)),
            call_stack: vec![Address::new(9), Address::new(10), Address::new(20)],
        })
        .chain((0..50).map(|index| Event {
            thread_id: ThreadId::new(7),
            sequence: EventSequence::new(index + 1_000),
            timestamp: EventTimestamp::from_ticks(index + 1_000),
            kind: EventKind::NotifyContention,
            payload: EventPayload::Object(ObjectId::new(12)),
            call_stack: vec![Address::new(20)],
        }))
        .collect::<Vec<_>>();
    Model::from_snapshot(DecodedSnapshot {
        events: Events {
            total_events: u64::try_from(events.len()).unwrap(),
            events,
            ..Events::default()
        },
        symbols: vec![
            Symbol {
                address: Address::new(10),
                name: Some("std::sync::mutex::lock".into()),
                filename: None,
                line: None,
                column: None,
            },
            Symbol {
                address: Address::new(20),
                name: Some("app::lock".into()),
                filename: Some("src/lib.rs".into()),
                line: Some(42),
                column: Some(3),
            },
        ],
        ..DecodedSnapshot::default()
    })
    .unwrap()
}

fn io_event(kind: EventKind, operation: u64, outcome: IoOutcome) -> Event {
    Event {
        thread_id: ThreadId::new(7),
        sequence: EventSequence::new(operation),
        timestamp: EventTimestamp::from_ticks(operation),
        kind,
        payload: EventPayload::Io(IoEvent {
            operation_id: IoOperationId::from_raw(operation).unwrap(),
            resource_id: IoResourceId::from_raw(u64::MAX).unwrap(),
            buffer_id: None,
            requested_bytes: 10,
            completed_bytes: 0,
            buffer_len: 10,
            buffer_span_count: 1,
            resource_kind: IoResourceKind::File,
            outcome,
        }),
        call_stack: Vec::new(),
    }
}

#[test]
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
    assert!(finding.evidence.contains("Contention events: 49"));
    assert!(matches!(finding.source, Some(FindingSource::Stack(_))));
    assert_eq!(finding.source.as_ref().unwrap().label(), "Stack");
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
        .map(|(i, file)| Symbol {
            address: Address::new(u64::try_from(i).unwrap() + 1),
            name: None,
            filename: Some((*file).into()),
            line: Some(12),
            column: None,
        })
        .collect();
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events,
            ..Events::default()
        },
        symbols,
        ..DecodedSnapshot::default()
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
    Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(id),
        timestamp: EventTimestamp::from_ticks(id),
        kind: EventKind::Allocation,
        payload: EventPayload::Allocation(Allocation {
            allocation_id: AllocationId::new(id),
            event_thread_id: EventThreadId::new(1),
            heap_id: HeapId::new(1),
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
            address: Address::new(id),
            size,
            alignment: 8,
        }),
        call_stack: vec![Address::new(frame)],
    }
}

#[test]
fn repeated_large_allocations_report_traffic_separately_from_live_bytes() {
    let mut free = allocation_event(1, 1 << 29, 1);
    free.kind = EventKind::Deallocation;
    free.sequence = EventSequence::new(3);
    free.timestamp = EventTimestamp::from_ticks(3);
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events: vec![allocation_event(1, 1 << 29, 1), allocation_event(2, 1 << 29, 1), free],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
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
fn small_allocations_keep_byte_units() {
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events: vec![allocation_event(1, 999, 1)],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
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
    let make_event = |sequence, stack| Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(sequence),
        kind: EventKind::MutexContention,
        payload: EventPayload::Object(ObjectId::new(8)),
        call_stack: stack,
    };
    for attributed in [false, true] {
        let stack = if attributed {
            vec![Address::new(99), Address::new(20)]
        } else {
            Vec::new()
        };
        let model = Model::from_snapshot(DecodedSnapshot {
            events: Events {
                events: vec![make_event(1, vec![]), make_event(2, vec![]), make_event(3, stack)],
                ..Events::default()
            },
            symbols: vec![Symbol {
                address: Address::new(20),
                name: Some("app::lock".into()),
                filename: None,
                line: None,
                column: None,
            }],
            ..DecodedSnapshot::default()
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
        ..Config::default()
    };
    let report = Analyzer::custom(vec![Box::new(FixedAnalysis { findings })], config).analyze(&empty_model(0, 0));

    assert_eq!(report.findings.len(), 20);
    assert_eq!(report.omitted, 12);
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
        6
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind.category() == Category::Cache)
            .count(),
        6
    );
}

#[test]
fn standard_analyzer_separates_cache_lookup_results_and_io_cancellations_from_errors() {
    let mut events = Vec::new();
    events.extend((0..60).map(|index| Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(index),
        timestamp: EventTimestamp::from_ticks(index),
        kind: EventKind::CacheMiss,
        payload: EventPayload::Object(ObjectId::new(u64::MAX)),
        call_stack: Vec::new(),
    }));
    events.extend((0..40).map(|index| Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(index + 60),
        timestamp: EventTimestamp::from_ticks(index + 60),
        kind: EventKind::CacheHit,
        payload: EventPayload::Object(ObjectId::new(u64::MAX)),
        call_stack: Vec::new(),
    }));
    events.extend((0..2).map(|index| Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(index + 100),
        timestamp: EventTimestamp::from_ticks(index + 100),
        kind: EventKind::CacheGetError,
        payload: EventPayload::Object(ObjectId::new(u64::MAX)),
        call_stack: Vec::new(),
    }));
    events.extend([
        io_event(EventKind::IoReadStarted, 1, IoOutcome::Pending),
        io_event(EventKind::IoReadFinished, 1, IoOutcome::Error),
        io_event(EventKind::IoWriteStarted, 2, IoOutcome::Pending),
        io_event(EventKind::IoWriteFinished, 2, IoOutcome::Canceled),
    ]);
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events,
            ..Events::default()
        },
        ..DecodedSnapshot::default()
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
fn io_failure_evidence_identifies_write_operations() {
    let mut finish = io_event(EventKind::IoWriteFinished, 1, IoOutcome::Error);
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events: vec![io_event(EventKind::IoWriteStarted, 1, IoOutcome::Pending), {
                finish.timestamp = EventTimestamp::from_ticks(2);
                finish
            }],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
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
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events: vec![failure, reassigned],
            ..Events::default()
        },
        ..DecodedSnapshot::default()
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
fn detector_specific_contention_advice_and_zero_lookup_caches_remain_distinct() {
    let mut events = Vec::new();
    events.push(Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(1),
        timestamp: EventTimestamp::from_ticks(1),
        kind: EventKind::CacheInserted,
        payload: EventPayload::Object(ObjectId::new(1)),
        call_stack: Vec::new(),
    });
    for (offset, kind, payload) in [
        (
            10,
            EventKind::ChannelSendContention,
            EventPayload::Numeric(seismograph::recorder::event::NumericEvent {
                object_id: ObjectId::new(2),
                value: 0,
            }),
        ),
        (
            20,
            EventKind::OnceContention,
            EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: None,
                type_id: None,
                subject_id: 1,
                related_id: 0,
                value_0: 0,
                value_1: 0,
            }),
        ),
    ] {
        events.push(Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(offset),
            timestamp: EventTimestamp::from_ticks(offset),
            kind,
            payload,
            call_stack: vec![Address::new(1)],
        });
    }
    events.extend((0..10).map(|offset| Event {
        thread_id: ThreadId::new(1),
        sequence: EventSequence::new(30 + offset),
        timestamp: EventTimestamp::from_ticks(30 + offset),
        kind: EventKind::MutexContention,
        payload: EventPayload::Object(ObjectId::new(3)),
        call_stack: vec![Address::new(1)],
    }));
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            events,
            ..Events::default()
        },
        symbols: vec![Symbol {
            address: Address::new(1),
            name: Some("app::wait".into()),
            filename: None,
            line: None,
            column: None,
        }],
        ..DecodedSnapshot::default()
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
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::BlockingTaskStarted,
            Some(1),
            task,
            2,
            [60_000_000, 0],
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
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            recording: Policies {
                runtime_tasks: seismograph::recorder::Policy::all(false),
                ..Policies::default()
            },
            events,
            ..Events::default()
        },
        sources: vec![runtime_source(&[1, 2])],
        ..DecodedSnapshot::default()
    })
    .unwrap();
    let report = Analyzer::new(Config {
        long_async_poll: jiff::SignedDuration::from_nanos(1),
        very_long_async_poll: jiff::SignedDuration::from_nanos(1_000_000),
        ..Config::default()
    })
    .analyze(&model);
    let poll = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongAsyncPoll)
        .unwrap();
    assert!(poll.evidence.contains("500ns"));
    let scheduling = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::LongSchedulingDelay)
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
    Event {
        thread_id: ThreadId::new(worker.unwrap_or(1)),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(timestamp),
        kind,
        payload: EventPayload::Runtime(RuntimeEvent {
            runtime_id: RuntimeId::from_raw(1).unwrap(),
            worker_id: worker.and_then(WorkerId::from_raw),
            type_id: TypeDescriptorId::from_raw(descriptor),
            subject_id: task,
            related_id: 0,
            value_0,
            value_1,
        }),
        call_stack: vec![Address::new(100)],
    }
}

fn runtime_source(descriptors: &[u64]) -> SourceSnapshot {
    let mut data = b"SEISRUNT".to_vec();
    data.extend(1_u16.to_le_bytes());
    data.extend(seismograph_runtime::snapshot::source::SCHEMA_VERSION.to_le_bytes());
    data.extend(0_u32.to_le_bytes());
    data.extend(u32::try_from(descriptors.len()).unwrap().to_le_bytes());
    for &descriptor in descriptors {
        let file = format!("src/task{descriptor}.rs");
        data.extend(TypeDescriptorId::from_raw(descriptor).unwrap().get().to_le_bytes());
        data.extend(u32::try_from(file.len()).unwrap().to_le_bytes());
        data.extend(7_u32.to_le_bytes());
        data.extend(3_u32.to_le_bytes());
        data.extend(file.as_bytes());
    }
    SourceSnapshot {
        id: seismograph_runtime::snapshot::source::ID,
        name: "runtime".into(),
        schema_version: seismograph_runtime::snapshot::source::SCHEMA_VERSION,
        data,
    }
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
    let model = Model::from_snapshot(DecodedSnapshot {
        events: Events {
            recording: Policies {
                runtime_tasks: seismograph::recorder::Policy::all(false),
                ..Policies::default()
            },
            events,
            ..Events::default()
        },
        sources: vec![runtime_source(&[1])],
        ..DecodedSnapshot::default()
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
    events.push(runtime_event(sequence, timestamp, EventKind::TaskEnqueued, None, 10, 0, [1, 0]));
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
            EventKind::TaskEnqueued,
            Some(2),
            task,
            0,
            [2, 2],
        ));
        sequence += 1;
        timestamp += 1;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskMaterialized,
            Some(2),
            task,
            2,
            [90_000_000, 0],
        ));
        sequence += 1;
        timestamp += 1_200_000_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskCompleted,
            Some(2),
            task,
            2,
            [1_200_000_000, 0],
        ));
        sequence += 1;
        timestamp += 1;
    }
    Model::from_snapshot(DecodedSnapshot {
        events: Events {
            total_events: u64::try_from(events.len()).unwrap(),
            recording: Policies {
                runtime_tasks: seismograph::recorder::Policy::all(false),
                ..Policies::default()
            },
            events,
            ..Events::default()
        },
        sources: vec![runtime_source(&[1, 2])],
        symbols: vec![Symbol {
            address: Address::new(100),
            name: Some("app::spawn".into()),
            filename: Some("src/spawn.rs".into()),
            line: Some(5),
            column: Some(2),
        }],
        ..DecodedSnapshot::default()
    })
    .unwrap()
}

#[test]
fn standard_analyzer_includes_async_and_blocking_runtime_categories() {
    let model = runtime_hotspot_model();
    let report = Analyzer::default().analyze(&model);
    for kind in [
        FindingKind::SlowTaskPoll,
        FindingKind::LongAsyncPoll,
        FindingKind::LongSchedulingDelay,
        FindingKind::BlockingQueue,
    ] {
        assert!(report.findings.iter().any(|finding| finding.kind == kind), "{kind:?}");
    }
    let advice = |kind| &report.findings.iter().find(|finding| finding.kind == kind).unwrap().next_step;
    assert!(advice(FindingKind::LongSchedulingDelay).contains("more async workers"));
    assert!(advice(FindingKind::BlockingQueue).contains("more blocking workers"));
    assert!(
        report
            .findings
            .iter()
            .filter(|finding| {
                matches!(
                    finding.kind,
                    FindingKind::SlowTaskPoll | FindingKind::LongAsyncPoll | FindingKind::LongSchedulingDelay | FindingKind::BlockingQueue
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
