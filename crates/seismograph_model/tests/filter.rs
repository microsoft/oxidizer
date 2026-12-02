// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public filtered-model contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use seismograph::recorder::Policies;
use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId, WorkerId};
use seismograph::recorder::thread::ThreadId;
use seismograph::snapshot::{DecodedSnapshot, Symbol};
use seismograph_model::filter::{Filter, Match, RuntimeStackMode, StackProvenance};
use seismograph_model::operations::{Family, Operation};
use seismograph_model::runtime::TaskKey;
use seismograph_model::{Model, ObjectIdentity};

fn event(sequence: u64, kind: EventKind, payload: EventPayload, stack: &[u64]) -> Event {
    Event {
        thread_id: ThreadId::new(sequence % 2 + 1),
        sequence: EventSequence::new(sequence),
        timestamp: EventTimestamp::from_ticks(sequence),
        kind,
        payload,
        call_stack: stack.iter().copied().map(Address::new).collect(),
    }
}

fn symbol(address: u64, name: &str) -> Symbol {
    Symbol {
        address: Address::new(address),
        name: Some(name.into()),
        filename: None,
        line: None,
        column: None,
    }
}

fn snapshot(events: Vec<Event>, symbols: Vec<Symbol>) -> DecodedSnapshot {
    DecodedSnapshot {
        events: Events {
            total_events: u64::try_from(events.len()).unwrap(),
            recording: Policies {
                runtime_tasks: seismograph::recorder::Policy::all(false),
                ..Policies::default()
            },
            events,
            ..Events::default()
        },
        symbols,
        ..DecodedSnapshot::default()
    }
}

fn runtime_payload(task: u64, worker: Option<u64>, descriptor: u64, value_0: u64, value_1: u64) -> EventPayload {
    EventPayload::Runtime(RuntimeEvent {
        runtime_id: RuntimeId::from_raw(1).unwrap(),
        worker_id: worker.and_then(WorkerId::from_raw),
        type_id: TypeDescriptorId::from_raw(descriptor),
        subject_id: task,
        related_id: 0,
        value_0,
        value_1,
    })
}

#[test]
fn parser_and_classification_preserve_original_text_and_unknown_policy() {
    let filter = Filter::parse(
        "crate:app module:worker::pool",
        "function:app::hidden",
        true,
        RuntimeStackMode::Spawn,
    )
    .unwrap();
    assert_eq!(filter.includes(), "crate:app module:worker::pool");
    assert_eq!(filter.excludes(), "function:app::hidden");
    assert_eq!(filter.runtime_stack(), &RuntimeStackMode::Spawn);
    assert_eq!(
        filter.classify(&StackProvenance::from_symbols([Some("core::run"), None])),
        Match::Unknown
    );
    assert!(filter.accepts(Match::Unknown));
    assert_eq!(
        Filter::parse("crate:bad-name", "", false, RuntimeStackMode::Event)
            .unwrap_err()
            .to_string(),
        "invalid filter rule \"crate:bad-name\": target must contain nonempty Rust identifiers separated by ::"
    );
}

#[test]
fn function_filters_match_the_implementing_type_not_the_trait_or_generic_argument() {
    let rule = Filter::parse("function:app::Worker::run", "", false, RuntimeStackMode::Event).unwrap();
    let classify = |symbol| rule.classify(&StackProvenance::from_symbols([Some(symbol)]));
    assert_eq!(
        classify("<app::Worker<core::option::Option<u8>> as pool::Run>::run::h0123456789abcdef"),
        Match::Included
    );
    assert_eq!(classify("app::Worker::<fn() -> u8>::run"), Match::Included);
    assert_eq!(classify("<pool::Worker<app::Worker> as app::Run>::run"), Match::Excluded);
    assert_eq!(classify("<app::Worker<core::option::Option<u8>>"), Match::Unknown);
    assert_eq!(classify("<app::Worker>"), Match::Unknown);
    assert_eq!(classify("   "), Match::Unknown);
    assert_eq!(classify("<app::Worker>::run"), Match::Included);
}

#[test]
fn invalid_rules_tell_the_user_which_target_to_fix() {
    for (text, reason) in [
        ("crate:app::worker", "crate target must be a single crate name"),
        ("module:worker", "target must include its crate"),
        ("function:run", "target must include its crate"),
        ("type:app::Worker", "use crate:, module:, or function:"),
        ("worker", "use crate:, module:, or function:"),
    ] {
        let error = Filter::parse("", text, false, RuntimeStackMode::Event).unwrap_err().to_string();
        assert!(error.contains(text) && error.contains(reason), "{error}");
    }
}

#[test]
fn equal_count_noncontiguous_models_are_independent_and_share_source_storage() {
    let model = Model::from_snapshot(snapshot(
        vec![
            event(1, EventKind::ArcClone, EventPayload::Object(ObjectId::new(1)), &[10]),
            event(2, EventKind::ArcClone, EventPayload::Object(ObjectId::new(2)), &[20]),
            event(3, EventKind::ArcClone, EventPayload::Object(ObjectId::new(3)), &[10]),
            event(4, EventKind::ArcClone, EventPayload::Object(ObjectId::new(4)), &[20]),
        ],
        vec![symbol(10, "one::work"), symbol(20, "two::work")],
    ))
    .unwrap();

    let one = model
        .filter(&Filter::parse("crate:one", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    let two = model
        .filter(&Filter::parse("crate:two", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();

    assert_eq!(model.capture().events().len(), 4);
    for event in model.capture().events().iter() {
        let id = event.id();
        let selected = one.capture().events().get(&id);
        assert_eq!(selected.map(|event| event.id()), id.get().is_multiple_of(2).then_some(id));
    }
    assert_eq!(
        one.capture().events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [0, 2]
    );
    assert_eq!(
        two.capture().events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [1, 3]
    );
    assert!(std::ptr::eq(model.capture().symbols(), one.capture().symbols()));
    assert!(std::ptr::eq(model.capture().symbols(), two.capture().symbols()));
    assert_eq!(one.selection().events.selected, two.selection().events.selected);
    assert_eq!(one.primitives().summary().events(), 2);
    assert_eq!(two.primitives().summary().events(), 2);
    assert_eq!(one.threads().threads().iter().map(|thread| thread.events().len()).sum::<usize>(), 2);
}

#[test]
fn hidden_allocation_endpoints_keep_complete_lifetime_context() {
    let allocation = Allocation {
        allocation_id: AllocationId::new(1),
        event_thread_id: EventThreadId::new(1),
        heap_id: HeapId::new(1),
        heap_kind: HeapKind::General,
        freed_after_heap_release: false,
        address: Address::new(0x1000),
        size: 64,
        alignment: 16,
    };
    let resize = Reallocation {
        allocation_id: AllocationId::new(1),
        heap_id: HeapId::new(1),
        heap_kind: HeapKind::General,
        old_address: Address::new(0x1000),
        new_address: Address::new(0x2000),
        old_size: 64,
        new_size: 4096,
        alignment: 16,
    };
    let model = Model::from_snapshot(snapshot(
        vec![
            event(1, EventKind::Allocation, EventPayload::Allocation(allocation), &[10]),
            event(2, EventKind::Reallocation, EventPayload::Reallocation(resize), &[20]),
        ],
        vec![symbol(10, "app::allocate"), symbol(20, "noise::resize")],
    ))
    .unwrap();
    let app = Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap();
    let view = model.filter(&app).unwrap();

    let record = view.allocations().records().next().unwrap();
    assert_eq!(record.event_id().get(), 0);
    assert_eq!(record.final_size(), 4096);
    assert_eq!(view.allocations().summary().live_bytes(), 4096);

    let resized = view
        .filter(&Filter::parse("crate:noise", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    let event = resized.capture().events().iter().next().unwrap();
    assert_eq!(event.kind(), EventKind::Reallocation);
    let resize_record = resized.allocations().record(&event.id()).unwrap();
    assert_eq!(resize_record.lifetime_id(), record.lifetime_id());
    assert_eq!(resize_record.final_size(), 4096);

    let restored = resized.filter(&app).unwrap();
    assert_eq!(restored.allocations().summary(), view.allocations().summary());
    assert_eq!(restored.allocations().hotspots()[0].allocated_bytes(), 64);
}

#[test]
fn runtime_spawn_mode_uses_spawn_provenance_and_event_mode_never_fabricates_a_poll() {
    let mut events = vec![
        event(1, EventKind::TaskSpawned, runtime_payload(7, None, 17, 0, 0), &[10]),
        event(2, EventKind::TaskPollStarted, runtime_payload(7, Some(1), 17, 0, 0), &[20]),
        event(3, EventKind::TaskPollFinished, runtime_payload(7, Some(1), 17, 1, 0), &[20]),
    ];
    for event in &mut events {
        event.thread_id = ThreadId::new(1);
    }
    let model = Model::from_snapshot(snapshot(events, vec![symbol(10, "app::spawn"), symbol(20, "noise::poll")])).unwrap();

    let spawned = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Spawn).unwrap())
        .unwrap();
    assert_eq!(spawned.capture().events().len(), 3);
    assert_eq!(spawned.runtime().summary().polls, 1);

    let event_view = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(event_view.capture().events().len(), 1);
    assert_eq!(event_view.runtime().summary().polls, 0);
    assert_eq!(event_view.runtime().diagnostics().skipped_polls(), 0);

    let incomplete = Model::from_snapshot(snapshot(
        vec![
            event(1, EventKind::TaskPollStarted, runtime_payload(7, Some(1), 17, 0, 0), &[10]),
            event(2, EventKind::TaskPollFinished, runtime_payload(7, Some(1), 17, 1, 0), &[20]),
        ],
        vec![symbol(10, "app::poll"), symbol(20, "noise::poll")],
    ))
    .unwrap()
    .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
    .unwrap();
    assert_eq!(incomplete.runtime().summary().polls, 0);
    assert_eq!(incomplete.runtime().diagnostics().skipped_polls(), 1);
}

#[test]
fn filtering_keeps_capture_wide_task_attribution_without_restoring_poll_boundaries() {
    let mut events = vec![
        event(1, EventKind::TaskPollStarted, runtime_payload(7, Some(1), 17, 0, 0), &[20]),
        event(2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(42)), &[10]),
        event(3, EventKind::TaskPollFinished, runtime_payload(7, Some(1), 17, 2, 0), &[20]),
    ];
    for event in &mut events {
        event.thread_id = ThreadId::new(1);
    }
    let model = Model::from_snapshot(snapshot(events, vec![symbol(10, "app::lock"), symbol(20, "runtime::poll")])).unwrap();
    let view = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(7).unwrap());

    assert_eq!(
        view.capture().events().iter().map(|event| event.kind()).collect::<Vec<_>>(),
        [EventKind::MutexAccess]
    );
    assert_eq!(view.runtime().summary().polls, 0);
    assert_eq!(view.task_history().summary().attributed(), 1);
    let occurrence = &view.task_history().task(&key).unwrap().operations()[0].occurrences()[0];
    let related = view.task_history().history(occurrence.history_id()).unwrap();
    assert_eq!(related.events()[0].actor(), Some(&key));
    assert!(related.events()[0].poll_id().is_some());
    assert_eq!(related.events()[0].boundaries(), (None, None));
}

#[test]
fn filtering_keeps_reused_arc_addresses_in_separate_capture_wide_lifetimes() {
    let object = EventPayload::Object(ObjectId::new(42));
    let mut events = vec![
        event(1, EventKind::ArcCreate, object, &[20]),
        event(2, EventKind::ArcClone, object, &[10]),
        event(3, EventKind::ArcDrop, object, &[20]),
        event(4, EventKind::ArcCreate, object, &[20]),
        event(5, EventKind::ArcClone, object, &[10]),
        event(6, EventKind::ArcDrop, object, &[20]),
    ];
    for event in &mut events {
        event.thread_id = ThreadId::new(1);
    }
    let view = Model::from_snapshot(snapshot(
        events,
        vec![symbol(10, "app::clone"), symbol(20, "runtime::arc_lifetime")],
    ))
    .unwrap()
    .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
    .unwrap();

    assert_eq!(
        view.capture().events().iter().map(|event| event.kind()).collect::<Vec<_>>(),
        [EventKind::ArcClone, EventKind::ArcClone]
    );
    assert_eq!(view.task_history().summary().unassigned(), 2);
    let histories = view.task_history().histories();
    assert_eq!(histories.len(), 2);
    for history in histories {
        assert_eq!(history.family(), Family::Arc);
        assert_eq!(history.identity(), &ObjectIdentity::Address(ObjectId::new(42)));
        assert_eq!(history.events().len(), 1);
        assert_eq!(history.events()[0].operation(), Operation::ArcClone);
    }
    assert_ne!(histories[0].id(), histories[1].id());
}

#[test]
fn filtering_keeps_capture_wide_ambiguous_actor_evidence() {
    let mut events = vec![
        event(1, EventKind::BlockingTaskStarted, runtime_payload(20, Some(2), 17, 0, 0), &[20]),
        event(2, EventKind::TaskPollStarted, runtime_payload(10, Some(1), 18, 0, 0), &[20]),
        event(3, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(42)), &[10]),
        event(4, EventKind::TaskPollFinished, runtime_payload(10, Some(1), 18, 2, 0), &[20]),
        event(5, EventKind::BlockingTaskCompleted, runtime_payload(20, Some(2), 17, 4, 0), &[20]),
    ];
    for event in &mut events {
        event.thread_id = ThreadId::new(1);
    }
    let view = Model::from_snapshot(snapshot(events, vec![symbol(10, "app::lock"), symbol(20, "runtime::boundary")]))
        .unwrap()
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();

    assert_eq!(view.capture().events().len(), 1);
    assert_eq!(view.task_history().summary().ambiguous(), 1);
    let event = &view.task_history().histories()[0].events()[0];
    assert!(event.ambiguous());
    assert!(event.actor().is_none());
}
