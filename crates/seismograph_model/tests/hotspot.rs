// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public hotspot analysis and report contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use seismograph::recorder::Policies;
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

fn finding(category: Category, kind: FindingKind, title: &str, location: &str, score: u64) -> Finding {
    Finding {
        severity: Severity::High,
        category,
        kind,
        title: title.into(),
        evidence: "retained evidence".into(),
        location: location.into(),
        explanation: "The evidence can delay work.".into(),
        agent_instruction: "Reduce the measured work and compare the same workload.".into(),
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
    insta::assert_debug_snapshot!("configuration", config);
    let serialized = serde_json::to_string(&config).unwrap();
    let restored: Config = serde_json::from_str(&serialized).unwrap();
    insta::assert_debug_snapshot!(restored == config, @"true");
}

#[test]
fn configuration_rejects_unknown_fields_duplicates_and_invalid_values() {
    let errors = [
        r#"{"contention_event": 1}"#,
        r#"{"contention_events": 1, "contention_events": 2}"#,
        r#"{"long_async_poll_nanos": 5000000}"#,
        r#"{"long_async_poll": 5000000}"#,
        r#"{"long_async_poll": "not a duration"}"#,
        r#"{"max_findings": -1}"#,
        r#"{"max_findings": 1.5}"#,
        r#"{"max_findings": "20"}"#,
    ]
    .map(|json| serde_json::from_str::<Config>(json).unwrap_err().to_string());
    insta::assert_debug_snapshot!("configuration_errors", errors);
}

fn contention_model(events: u64) -> Model {
    let events = (0..events)
        .map(|index| Event {
            thread_id: ThreadId::new(7),
            sequence: EventSequence::new(index),
            timestamp: EventTimestamp::from_ticks(index),
            kind: EventKind::MutexContention,
            payload: EventPayload::Object(ObjectId::new(11)),
            call_stack: vec![Address::new(10), Address::new(20)],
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

    let mut config = Config::default();
    config.contention_events = 40;
    let report = Analyzer::new(config).analyze(&model);

    assert_eq!(report.findings.len(), 1);
    let finding = &report.findings[0];
    assert_eq!(finding.title, "Mutex contention");
    assert_eq!(finding.location, "app::lock (lib.rs:42)");
    assert!(finding.evidence.contains("49 retained Contention events"));
    assert!(matches!(finding.source, Some(FindingSource::Stack(_))));
}

#[test]
fn analyzer_accepts_complete_and_filtered_models() {
    let model = contention_model(50);
    let filtered = model
        .filter(&Filter::parse("function:std::sync::mutex::lock", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    let mut config = Config::default();
    config.contention_events = 40;
    let analyzer = Analyzer::new(config);

    assert_eq!(model.capture().events().len(), 100);
    assert_eq!(filtered.capture().events().len(), 50);
    assert_eq!(analyzer.analyze(&model).findings.len(), 1);
    let filtered_report = analyzer.analyze(&filtered);
    assert_eq!(filtered_report.findings.len(), 1);
    assert_eq!(filtered_report.findings[0].title, "Mutex contention");
}

#[test]
fn analyzer_keeps_nonadjacent_duplicates_and_applies_stable_ties() {
    let findings = vec![
        finding(Category::Allocation, FindingKind::Allocation, "same", "same", 100),
        finding(Category::Contention, FindingKind::Contention, "between", "same", 90),
        finding(Category::Allocation, FindingKind::Allocation, "same", "same", 80),
        finding(Category::Allocation, FindingKind::Allocation, "same", "same", 70),
        finding(Category::AsyncRuntime, FindingKind::LongAsyncPoll, "async", "same", 60),
    ];
    let report = Analyzer::custom(vec![Box::new(FixedAnalysis { findings })], Config::default()).analyze(&empty_model(0, 0));

    assert_eq!(
        report.findings.iter().map(|finding| finding.score).collect::<Vec<_>>(),
        [100, 90, 80, 60]
    );
}

#[test]
fn analyzer_applies_slow_poll_category_and_report_caps() {
    let slow = (0..7).map(|index| {
        finding(
            Category::AsyncRuntime,
            FindingKind::SlowTaskPoll,
            &format!("slow {index}"),
            &format!("slow {index}"),
            1_000 - index,
        )
    });
    let asynchronous = (0..5).map(|index| {
        finding(
            Category::AsyncRuntime,
            FindingKind::LongAsyncPoll,
            &format!("async {index}"),
            &format!("async {index}"),
            900 - index,
        )
    });
    let allocations = (0..10).map(|index| {
        finding(
            Category::Allocation,
            FindingKind::Allocation,
            &format!("allocation {index}"),
            &format!("allocation {index}"),
            800 - index,
        )
    });
    let cache = (0..10).map(|index| {
        finding(
            Category::Cache,
            FindingKind::CacheMisses,
            &format!("cache {index}"),
            &format!("cache {index}"),
            700 - index,
        )
    });
    let findings = slow.chain(asynchronous).chain(allocations).chain(cache).collect();
    let report = Analyzer::custom(vec![Box::new(FixedAnalysis { findings })], Config::default()).analyze(&empty_model(0, 0));

    assert_eq!(report.findings.len(), 20);
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.category == Category::AsyncRuntime)
            .count(),
        8
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.kind == FindingKind::SlowTaskPoll)
            .count(),
        5
    );
    assert_eq!(
        report
            .findings
            .iter()
            .filter(|finding| finding.category == Category::Allocation)
            .count(),
        8
    );
    assert_eq!(
        report.findings.iter().filter(|finding| finding.category == Category::Cache).count(),
        4
    );
}

#[test]
fn standard_analyzer_uses_typed_io_and_cache_semantics_with_existing_text() {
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
    insta::assert_debug_snapshot!("io_cache_hotspots", report);
    let report = Analyzer::default().analyze(&model);
    let io = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::IoFailures)
        .unwrap();
    assert_eq!(io.evidence, "1 errors across 1 reads and 1 writes");
    assert!(matches!(io.source, Some(FindingSource::Event(_))));
    let errors = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::CacheErrors)
        .unwrap();
    assert_eq!(errors.evidence, "2 errors across 102 lookup outcomes");
    let misses = report
        .findings
        .iter()
        .find(|finding| finding.kind == FindingKind::CacheMisses)
        .unwrap();
    assert_eq!(misses.evidence, "40 hits, 60 misses, 2 errors (58% misses)");
}

fn runtime_event(
    sequence: u64,
    timestamp: u64,
    kind: EventKind,
    worker: Option<u64>,
    task: u64,
    descriptor: u64,
    value_0: u64,
    value_1: u64,
) -> Event {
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
fn standard_analyzer_includes_async_and_blocking_runtime_categories() {
    let mut events = vec![runtime_event(1, 0, EventKind::WorkerStarted, Some(1), 1, 0, 1, u64::from(u32::MAX))];
    let mut sequence = 2_u64;
    let mut timestamp = 1_u64;
    events.push(runtime_event(sequence, timestamp, EventKind::TaskEnqueued, None, 10, 0, 1, 0));
    sequence += 1;
    for duration in [10_000_000, 20_000_000, 30_000_000] {
        events.push(runtime_event(sequence, timestamp, EventKind::TaskReady, None, 10, 1, 0, 0));
        sequence += 1;
        timestamp += 50_000_000;
        events.push(runtime_event(sequence, timestamp, EventKind::TaskPollStarted, Some(1), 10, 1, 0, 0));
        sequence += 1;
        timestamp += duration;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            10,
            1,
            duration,
            0,
        ));
        sequence += 1;
        timestamp += 1;
    }
    for _ in 0..7 {
        events.push(runtime_event(sequence, timestamp, EventKind::TaskPollStarted, Some(1), 10, 1, 0, 0));
        sequence += 1;
        timestamp += 600_000;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskPollFinished,
            Some(1),
            10,
            1,
            600_000,
            0,
        ));
        sequence += 1;
        timestamp += 1;
    }

    events.push(runtime_event(
        sequence,
        timestamp,
        EventKind::WorkerStarted,
        Some(2),
        2,
        0,
        2,
        u64::from(u32::MAX),
    ));
    sequence += 1;
    timestamp += 1;
    for task in 20..23 {
        events.push(runtime_event(sequence, timestamp, EventKind::TaskEnqueued, Some(2), task, 0, 2, 2));
        sequence += 1;
        timestamp += 1;
        events.push(runtime_event(
            sequence,
            timestamp,
            EventKind::TaskMaterialized,
            Some(2),
            task,
            2,
            90_000_000,
            0,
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
            1_200_000_000,
            0,
        ));
        sequence += 1;
        timestamp += 1;
    }
    let model = Model::from_snapshot(DecodedSnapshot {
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
    .unwrap();

    let report = Analyzer::default().analyze(&model);
    for kind in [
        FindingKind::SlowTaskPoll,
        FindingKind::LongAsyncPoll,
        FindingKind::LongSchedulingDelay,
        FindingKind::BlockingQueue,
    ] {
        assert!(report.findings.iter().any(|finding| finding.kind == kind), "{kind:?}");
    }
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
    insta::assert_debug_snapshot!(Analyzer::new(config).analyze(&model).findings, @"[]");
}
