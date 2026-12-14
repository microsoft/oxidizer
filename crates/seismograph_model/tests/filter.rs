// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public filtered-model contracts.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use seismograph::recorder::Policies;
use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::snapshot::{DecodedSnapshot, Symbol};
use seismograph_model::filter::{Filter, Match, RuntimeStackMode, StackProvenance};
use seismograph_model::operations::{Family, Operation};
use seismograph_model::runtime::TaskKey;
use seismograph_model::{Model, ObjectIdentity};

fn event(sequence: u64, kind: EventKind, payload: EventPayload, stack: &[u64]) -> Event {
    Event::new(ThreadId::new(sequence % 2 + 1), EventSequence::new(sequence), kind, payload)
        .timestamp(EventTimestamp::from_ticks(sequence))
        .call_stack(stack.iter().copied().map(Address::new).collect())
}

#[test]
fn direct_stack_indexes_keep_unknown_and_first_stack_provenance_distinct() {
    let model = Model::from_snapshot(snapshot(
        vec![
            event(1, EventKind::ArcClone, EventPayload::Object(ObjectId::new(1)), &[]),
            event(2, EventKind::ArcClone, EventPayload::Object(ObjectId::new(2)), &[10]),
        ],
        vec![symbol(10, "app::work")],
    ))
    .unwrap();
    let filtered = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();

    assert_eq!(
        filtered.capture().events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(
        (
            filtered.selection().events.reported,
            filtered.selection().events.selected,
            filtered.selection().events.unknown,
        ),
        (2, 1, 1)
    );
}

fn symbol(address: u64, name: &str) -> Symbol {
    {
        let mut value = Symbol::new(Address::new(address));
        value.name = Some(name.into());
        value
    }
}

fn snapshot(events: Vec<Event>, symbols: Vec<Symbol>) -> DecodedSnapshot {
    {
        let mut value = DecodedSnapshot::new();
        value.events = {
            let mut value = Events::new();
            value.total_events = u64::try_from(events.len()).unwrap();
            value.recording = Policies::new().runtime_tasks(seismograph::recorder::Policy::enabled());
            value.events = events;
            value
        };
        value.symbols = symbols;
        value
    }
}

fn runtime_payload(task: u64, _worker: Option<u64>, _descriptor: u64, value_0: u64, value_1: u64) -> EventPayload {
    EventPayload::Runtime(
        RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
            .subject_id(task)
            .value_0(value_0)
            .value_1(value_1),
    )
}

#[test]
fn partial_stack_matches_remain_unknown_when_exclusions_are_active() {
    let model = Model::from_snapshot(snapshot(
        vec![
            event(1, EventKind::ArcClone, EventPayload::Object(ObjectId::new(1)), &[10]),
            event(2, EventKind::ArcClone, EventPayload::Object(ObjectId::new(2)), &[10, 20]),
        ],
        vec![symbol(10, "app::work")],
    ))
    .unwrap();
    let filtered = model
        .filter(&Filter::parse("crate:app", "crate:noise", false, RuntimeStackMode::Event).unwrap())
        .unwrap();

    assert_eq!(filtered.selection().events.unknown, 1);
    assert_eq!(
        filtered.capture().events().iter().map(|event| event.id().get()).collect::<Vec<_>>(),
        [0]
    );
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
    assert!(!filter.accepts(Match::Excluded));
    assert!(filter.is_active());
    assert!(!Filter::default().is_active());
    let exclude_only = Filter::parse("", "module:app::private", false, RuntimeStackMode::Event).unwrap();
    assert_eq!(
        exclude_only.classify(&StackProvenance::from_symbols([Some("app::private::work")])),
        Match::Excluded
    );
    assert_eq!(
        exclude_only.classify(&StackProvenance::from_symbols([Some("app::public::work")])),
        Match::Included
    );
    assert_eq!(
        exclude_only.classify(&StackProvenance::from_symbols([Some("app::privateish::work")])),
        Match::Included
    );
    assert!(!exclude_only.accepts(Match::Unknown));
    assert!(!exclude_only.accepts(Match::Excluded));
    assert!(exclude_only.accepts(Match::Included));
    assert!(Filter::default().accepts(Match::Excluded));
    assert_eq!(
        Filter::default().classify(&StackProvenance::from_symbols(std::iter::empty())),
        Match::Included
    );
    assert_eq!(
        filter.classify(&StackProvenance::from_symbols([Some("app::public::work"), None])),
        Match::Unknown
    );
    assert_eq!(
        exclude_only.classify(&StackProvenance::from_symbols(std::iter::empty())),
        Match::Unknown
    );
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
    assert_eq!(classify("app::Worker::run::{{closure}}"), Match::Excluded);
    let closure = Filter::parse("module:app::Worker::run", "", false, RuntimeStackMode::Event).unwrap();
    assert_eq!(
        closure.classify(&StackProvenance::from_symbols([Some(
            "app::Worker::run::{{closure}}::h0123456789abcdef"
        )])),
        Match::Included
    );
    let async_block = Filter::parse("module:app::Worker::run", "", false, RuntimeStackMode::Event).unwrap();
    assert_eq!(
        async_block.classify(&StackProvenance::from_symbols([Some("app::Worker::run::{{async_block}}")])),
        Match::Included
    );
    let raw = Filter::parse("function:r#type::_worker::run", "", false, RuntimeStackMode::Event).unwrap();
    assert_eq!(
        raw.classify(&StackProvenance::from_symbols([Some("r#type::_worker::run")])),
        Match::Included
    );
    assert_eq!(classify("<app::Outer<app::Inner<u8>> as pool::Run>::run"), Match::Excluded);
    assert_eq!(classify("<app::Worker<app::Inner<u8>> as pool::Run>::run"), Match::Included);
    assert_eq!(classify("app::Worker::run::h0123456789abcdeg"), Match::Excluded);
    assert_eq!(classify("app::Worker::run::hG123456789abcdef"), Match::Excluded);
    assert_eq!(classify("app::Worker::<u8>::run"), Match::Included);
    assert_eq!(classify("app::Worker::bad-name"), Match::Unknown);
    assert_eq!(classify("<app::Worker as pool::Run"), Match::Unknown);
    assert_eq!(classify("<bad-name as pool::Run>::run"), Match::Unknown);
    assert_eq!(classify("app::Worker<u8"), Match::Unknown);
    let outer = Filter::parse("function:app::Outer::run", "", false, RuntimeStackMode::Event).unwrap();
    assert_eq!(
        outer.classify(&StackProvenance::from_symbols([Some(
            "<app::Outer<app::Inner<core::option::Option<u8>>> as pool::Run>::run"
        )])),
        Match::Included
    );
    assert_eq!(
        outer.classify(&StackProvenance::from_symbols([Some(
            "<app::Outer<<app::Inner as app::Trait>::Item> as pool::Run>::run"
        )])),
        Match::Included
    );
}

#[test]
fn invalid_rules_tell_the_user_which_target_to_fix() {
    for (text, reason) in [
        ("crate:app::worker", "crate target must be a single crate name"),
        ("module:worker", "target must include its crate"),
        ("function:run", "target must include its crate"),
        ("type:app::Worker", "use crate:, module:, or function:"),
        ("worker", "use crate:, module:, or function:"),
        ("crate:9app", "nonempty Rust identifiers"),
        ("module:app::", "nonempty Rust identifiers"),
        ("function:app::worker-name", "nonempty Rust identifiers"),
        ("function:r##type::run", "nonempty Rust identifiers"),
    ] {
        let error = Filter::parse("", text, false, RuntimeStackMode::Event).unwrap_err().to_string();
        assert!(error.contains(text) && error.contains(reason), "{error}");
    }
    Filter::parse("crate:app,module:app::worker", "", false, RuntimeStackMode::Event).unwrap();
    Filter::parse("function:app::worker_name::run", "", false, RuntimeStackMode::Event).unwrap();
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
    assert_eq!(
        (
            model.selection().active,
            model.selection().events.reported,
            model.selection().events.selected,
            model.selection().events.unknown,
            model.selection().allocations.reported,
            model.selection().tasks.reported,
        ),
        (false, 4, 4, 0, 0, 0)
    );
    assert_eq!(
        (
            one.selection().active,
            one.selection().events.reported,
            one.selection().events.selected,
            one.selection().events.unknown,
            one.selection().allocations.reported,
            one.selection().tasks.reported,
        ),
        (true, 4, 2, 0, 0, 0)
    );
    assert_eq!(
        (
            one.capture().events().summary().reported,
            one.capture().events().summary().retained,
            one.capture().events().summary().lost,
            one.capture().events().summary().selected,
        ),
        (Some(4), 4, Some(0), 2)
    );
    let unchanged = one.filter(&Filter::default()).unwrap();
    assert_eq!(unchanged.selection(), one.selection());
    assert_eq!(
        unchanged
            .capture()
            .events()
            .iter()
            .map(|event| event.id().get())
            .collect::<Vec<_>>(),
        [0, 2]
    );
    assert_eq!(one.primitives().summary().events(), 2);
    assert_eq!(two.primitives().summary().events(), 2);
    assert_eq!(one.threads().threads().iter().map(|thread| thread.events().len()).sum::<usize>(), 2);
}

#[test]
fn filtering_clones_and_filtered_models_reuses_capture_selection() {
    let model = Model::from_snapshot(snapshot(
        vec![
            event(1, EventKind::ArcClone, EventPayload::Object(ObjectId::new(1)), &[10]),
            event(2, EventKind::ArcClone, EventPayload::Object(ObjectId::new(2)), &[20]),
        ],
        vec![symbol(10, "alpha::work"), symbol(20, "beta::work")],
    ))
    .unwrap();
    let cloned = model.clone();
    let alpha = Filter::parse("crate:alpha", "", false, RuntimeStackMode::Event).unwrap();
    let beta = Filter::parse("crate:beta", "", false, RuntimeStackMode::Event).unwrap();

    let filtered_alpha = cloned.filter(&alpha).unwrap();
    let refiltered_beta = filtered_alpha.filter(&beta).unwrap();
    let direct_beta = model.filter(&beta).unwrap();

    assert_eq!(
        filtered_alpha
            .capture()
            .events()
            .iter()
            .map(|event| event.id().get())
            .collect::<Vec<_>>(),
        [0]
    );
    assert_eq!(
        refiltered_beta
            .capture()
            .events()
            .iter()
            .map(|event| event.id().get())
            .collect::<Vec<_>>(),
        [1]
    );
    assert_eq!(
        direct_beta
            .capture()
            .events()
            .iter()
            .map(|event| event.id().get())
            .collect::<Vec<_>>(),
        [1]
    );
}

#[test]
fn io_operations_merge_stack_provenance_and_preserve_unknown_evidence() {
    let io = |operation, kind, stack: &[u64]| {
        event(
            operation,
            kind,
            EventPayload::Io(
                IoEvent::new(
                    IoOperationId::from_raw(1).unwrap(),
                    IoResourceId::from_raw(1).unwrap(),
                    IoResourceKind::File,
                    if kind == EventKind::IoReadStarted {
                        IoOutcome::Pending
                    } else {
                        IoOutcome::Success
                    },
                )
                .requested_bytes(8)
                .completed_bytes(8)
                .buffer_len(8)
                .buffer_span_count(1),
            ),
            stack,
        )
    };
    let model = Model::from_snapshot(snapshot(
        vec![io(1, EventKind::IoReadStarted, &[10]), io(2, EventKind::IoReadFinished, &[])],
        vec![symbol(10, "app::read")],
    ))
    .unwrap();

    let hidden_unknown = model
        .filter(&Filter::parse("crate:other", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert!(hidden_unknown.capture().events().is_empty());
    assert_eq!(
        (
            hidden_unknown.selection().events.reported,
            hidden_unknown.selection().events.selected,
            hidden_unknown.selection().events.unknown,
        ),
        (2, 0, 2)
    );

    let shown_unknown = model
        .filter(&Filter::parse("crate:other", "", true, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(shown_unknown.capture().events().len(), 2);
    assert_eq!(shown_unknown.selection().events.unknown, 2);

    let app = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(app.capture().events().len(), 2);

    let complete = Model::from_snapshot(snapshot(
        vec![io(1, EventKind::IoReadStarted, &[10]), io(2, EventKind::IoReadFinished, &[10])],
        vec![symbol(10, "noise::read")],
    ))
    .unwrap()
    .filter(&Filter::parse("crate:other", "", false, RuntimeStackMode::Event).unwrap())
    .unwrap();
    assert_eq!(complete.selection().events.unknown, 0);
    assert!(complete.capture().events().is_empty());
}

#[test]
fn filtered_threads_drop_metadata_only_members_but_keep_selected_names() {
    let mut input = snapshot(
        vec![event(1, EventKind::ArcClone, EventPayload::Object(ObjectId::new(1)), &[10])],
        vec![symbol(10, "app::work")],
    );
    input.events.threads = vec![
        ThreadLog::new(ThreadId::new(2)).total_events(1).name("selected"),
        ThreadLog::new(ThreadId::new(9))
            .total_events(7)
            .lost_events(3)
            .name("metadata only"),
    ];
    let model = Model::from_snapshot(input).unwrap();
    let filtered = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();

    assert_eq!(model.threads().threads().len(), 2);
    let [thread] = filtered.threads().threads() else {
        panic!("expected only the selected event thread");
    };
    assert_eq!(thread.id(), ThreadId::new(2));
    assert_eq!(thread.name(), Some("selected"));
    assert_eq!(thread.events().summary().reported, None);
    assert_eq!(thread.events().summary().lost, None);
}

#[test]
fn hidden_allocation_endpoints_keep_complete_lifetime_context() {
    let allocation = Allocation::new(
        AllocationId::new(1),
        EventThreadId::new(1),
        HeapId::new(1),
        HeapKind::General,
        Address::new(0x1000),
    )
    .size(64)
    .alignment(16);
    let resize = Reallocation::new(
        AllocationId::new(1),
        HeapId::new(1),
        HeapKind::General,
        Address::new(0x1000),
        Address::new(0x2000),
    )
    .old_size(64)
    .new_size(4096)
    .alignment(16);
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
    assert_eq!(
        (
            view.selection().allocations.reported,
            view.selection().allocations.selected,
            view.selection().allocations.unknown,
        ),
        (1, 1, 0)
    );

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
        event(4, EventKind::ArcClone, EventPayload::Object(ObjectId::new(1)), &[20]),
    ];
    for event in &mut events {
        event.thread_id = ThreadId::new(1);
    }
    let model = Model::from_snapshot(snapshot(events, vec![symbol(10, "app::spawn"), symbol(20, "noise::poll")])).unwrap();

    let spawned = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Spawn).unwrap())
        .unwrap();
    assert_eq!(
        spawned.capture().events().iter().map(|event| event.kind()).collect::<Vec<_>>(),
        [EventKind::TaskSpawned, EventKind::TaskPollStarted, EventKind::TaskPollFinished]
    );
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
    assert_eq!(
        (
            view.selection().tasks.reported,
            view.selection().tasks.selected,
            view.selection().tasks.unknown,
        ),
        (1, 1, 1)
    );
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
fn filtering_discards_empty_earlier_histories_without_hiding_later_matches() {
    let object = EventPayload::Object(ObjectId::new(42));
    let mut events = vec![
        event(1, EventKind::ArcCreate, object, &[20]),
        event(2, EventKind::ArcClone, object, &[20]),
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

    let [history] = view.task_history().histories() else {
        panic!("expected only the selected later lifetime");
    };
    assert_eq!(history.id(), view.task_history().history(history.id()).unwrap().id());
    assert_eq!(history.events().len(), 1);
    assert_eq!(history.events()[0].operation(), Operation::ArcClone);
    assert_eq!(history.events()[0].event_id().get(), 4);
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one filter integration test exercises sparse, dense, bitset-word-boundary, and Spawn-vs-Event projection contracts together"
)]
fn filtering_covers_sparse_projection_high_indices_multi_record_lifetimes_and_spawn_counts() {
    let alloc = |id: u64, addr: u64, size: u64| {
        EventPayload::Allocation(
            Allocation::new(
                AllocationId::new(id),
                EventThreadId::new(0),
                HeapId::new(1),
                HeapKind::General,
                Address::new(addr),
            )
            .size(size)
            .alignment(8),
        )
    };
    let resize = |id: u64, old_addr: u64, new_addr: u64, old_size: u64, new_size: u64| {
        EventPayload::Reallocation(
            Reallocation::new(
                AllocationId::new(id),
                HeapId::new(1),
                HeapKind::General,
                Address::new(old_addr),
                Address::new(new_addr),
            )
            .old_size(old_size)
            .new_size(new_size)
            .alignment(8),
        )
    };

    let mut events = Vec::new();
    let mut seq = 1_u64;
    let mut push = |thread: u64, kind: EventKind, payload: EventPayload, stack: &[u64]| {
        let mut ev = Event::new(ThreadId::new(thread), EventSequence::new(seq), kind, payload)
            .timestamp(EventTimestamp::from_ticks(seq))
            .call_stack(stack.iter().copied().map(Address::new).collect());
        ev.thread_id = ThreadId::new(thread);
        events.push(ev);
        seq += 1;
    };

    // 65 noise objects push later selected events past bitset word index 64 and make projection sparse.
    for obj in 1..=65_u64 {
        push(1, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(obj)), &[20]);
    }
    // Task 1: spawned by noise (20), polled by app (10) with two attributed events (one alloc, one mutex).
    push(1, EventKind::TaskSpawned, runtime_payload(1, None, 0, 16, 0), &[20]);
    push(1, EventKind::TaskPollStarted, runtime_payload(1, Some(1), 0, 0, 1), &[10]);
    push(1, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(500)), &[10]);
    push(1, EventKind::Allocation, alloc(501, 0x501, 32), &[10]);
    push(1, EventKind::TaskPollFinished, runtime_payload(1, Some(1), 0, 16, 0), &[10]);

    // Task 2: spawned by app (10), polled by noise (20) with a noise-stack mutex event and an app-stack alloc.
    push(2, EventKind::TaskSpawned, runtime_payload(2, None, 0, 16, 0), &[10]);
    push(2, EventKind::TaskPollStarted, runtime_payload(2, Some(2), 0, 0, 1), &[20]);
    push(2, EventKind::Allocation, alloc(601, 0x601, 64), &[10]);
    push(2, EventKind::TaskPollFinished, runtime_payload(2, Some(2), 0, 16, 0), &[20]);

    // Interleaved 3-record lifetime (602) and 2-record lifetime (603), all selected by app (10), plus a CacheHit (no history).
    push(2, EventKind::Allocation, alloc(602, 0x602, 16), &[10]);
    push(2, EventKind::Allocation, alloc(603, 0x603, 24), &[10]);
    push(2, EventKind::Reallocation, resize(602, 0x602, 0x612, 16, 48), &[10]);
    push(2, EventKind::Deallocation, alloc(603, 0x603, 24), &[10]);
    push(2, EventKind::Deallocation, alloc(602, 0x612, 48), &[10]);
    push(2, EventKind::CacheHit, EventPayload::Object(ObjectId::new(700)), &[10]);

    // Two-event lifetime where only the second event (dealloc) matches app (10) in sparse mode.
    push(2, EventKind::Allocation, alloc(604, 0x604, 16), &[20]);
    push(2, EventKind::Deallocation, alloc(604, 0x604, 16), &[10]);
    // Two-event lifetime where only the first event (alloc) matches app (10) in sparse mode.
    push(2, EventKind::Allocation, alloc(605, 0x605, 16), &[10]);
    push(2, EventKind::Deallocation, alloc(605, 0x605, 16), &[20]);

    let mut snap = snapshot(events, vec![symbol(10, "app::work"), symbol(20, "noise::work")]);
    snap.events.threads = vec![
        ThreadLog::new(ThreadId::new(1)).name("worker-1"),
        ThreadLog::new(ThreadId::new(2)).name("worker-2"),
    ];
    let model = Model::from_snapshot(snap).unwrap();

    // Event mode (sparse projection: 14 selected events vs 73+ histories).
    let event_view = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(event_view.selection().tasks.selected, 2);
    assert_eq!(event_view.selection().allocations.selected, 5);
    assert_eq!(event_view.allocations().summary().reallocations(), 1);
    let lt_602 = event_view
        .allocations()
        .lifetimes()
        .iter()
        .find(|lt| lt.records().len() == 3)
        .unwrap();
    assert_eq!(
        lt_602
            .records()
            .map(seismograph_model::allocations::Record::operation)
            .collect::<Vec<_>>(),
        [Operation::Allocation, Operation::Reallocation, Operation::Deallocation]
    );
    let lt_603 = event_view
        .allocations()
        .lifetimes()
        .iter()
        .find(|lt| lt.records().len() == 2)
        .unwrap();
    assert_eq!(
        lt_603
            .records()
            .map(seismograph_model::allocations::Record::operation)
            .collect::<Vec<_>>(),
        [Operation::Allocation, Operation::Deallocation]
    );
    // Filtered owner histograms reflect the selected allocation origin sizes (not resize sizes) on thread 2.
    let owner_2 = event_view.allocations().owners().iter().find(|o| o.thread_id().get() == 2).unwrap();
    // 601: 64B (bucket 7), 602: 16B (bucket 5), 603: 24B (bucket 5), 605: 16B (bucket 5) -> 3 in bucket 5, 1 in bucket 7, 0 in bucket 6 (48B resize).
    assert_eq!(owner_2.allocated_histogram()[5], 3);
    assert_eq!(owner_2.allocated_histogram()[6], 0);
    assert_eq!(owner_2.allocated_histogram()[7], 1);

    // Sparse projection keeps 2-event history order and 1-of-2 partial histories.
    let h_603 = event_view
        .task_history()
        .histories()
        .iter()
        .find(|h| h.identity() == &ObjectIdentity::Allocation(lt_603.id()))
        .unwrap();
    assert_eq!(
        h_603
            .events()
            .iter()
            .map(seismograph_model::task_history::HistoryEvent::operation)
            .collect::<Vec<_>>(),
        [Operation::Allocation, Operation::Deallocation]
    );

    // Spawn mode: Task 2 is spawned by app (selected), Task 1 is spawned by noise (excluded) but has app-stack attributed events.
    let spawn_view = model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Spawn).unwrap())
        .unwrap();
    assert_eq!(spawn_view.selection().allocations.selected, 5);
    assert_eq!(spawn_view.selection().tasks.selected, 2);
    assert_eq!(spawn_view.selection().events.selected, 14);

    // Dense projection with excluded 1-event and 2-event histories (`HistoryEvents::One`/`Two` exclusion)
    // plus a 3-event lifetime filtered down to 2 events (`HistoryEvents::from_vec` len 2 ordering),
    // plus a poll-only task with unknown spawn provenance (exercises `show_unknown` task mark)
    // and a runtime-only task with no attributed operations (exercises `mark_actor` in Event and Spawn modes).
    let dense_model = Model::from_snapshot(snapshot(
        vec![
            event(1, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(1)), &[20]),
            event(2, EventKind::MutexRelease, EventPayload::Object(ObjectId::new(1)), &[20]),
            event(3, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(9)), &[20]),
            event(4, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(2)), &[10]),
            // 3-record lifetime where middle resize is noise -> filtered to 2 events [Allocation, Deallocation].
            event(5, EventKind::Allocation, alloc(701, 0x701, 16), &[10]),
            event(6, EventKind::Reallocation, resize(701, 0x701, 0x711, 16, 32), &[20]),
            event(7, EventKind::Deallocation, alloc(701, 0x711, 32), &[10]),
            // Poll-only task 30 (unknown spawn stack, noise poll), runtime-only task 31 (app spawn + app poll),
            // noise-spawned task 32 with an app-stack poll (only visible via Event-mode runtime event mark),
            // and noise-spawned parent task 35 polling while spawning app-stack child task 33 (verifies Spawn mode does not mark parent via actor_by_event).
            event(8, EventKind::TaskPollStarted, runtime_payload(30, Some(1), 0, 0, 1), &[20]),
            event(9, EventKind::TaskPollFinished, runtime_payload(30, Some(1), 10, 0, 1), &[20]),
            event(10, EventKind::TaskSpawned, runtime_payload(31, None, 0, 16, 0), &[10]),
            event(11, EventKind::TaskPollStarted, runtime_payload(31, Some(1), 0, 0, 1), &[10]),
            event(12, EventKind::TaskPollFinished, runtime_payload(31, Some(1), 10, 0, 1), &[10]),
            event(13, EventKind::TaskSpawned, runtime_payload(32, None, 0, 16, 0), &[20]),
            event(14, EventKind::TaskPollStarted, runtime_payload(32, Some(1), 0, 0, 1), &[10]),
            event(15, EventKind::TaskPollFinished, runtime_payload(32, Some(1), 10, 0, 1), &[10]),
            event(16, EventKind::TaskSpawned, runtime_payload(35, None, 0, 16, 0), &[20]),
            Event::new(
                ThreadId::new(3),
                EventSequence::new(1),
                EventKind::TaskPollStarted,
                runtime_payload(35, Some(1), 0, 0, 1),
            )
            .timestamp(EventTimestamp::from_ticks(17))
            .call_stack(vec![Address::new(20)]),
            Event::new(
                ThreadId::new(3),
                EventSequence::new(2),
                EventKind::TaskSpawned,
                runtime_payload(33, Some(35), 0, 16, 0),
            )
            .timestamp(EventTimestamp::from_ticks(18))
            .call_stack(vec![Address::new(10)]),
            Event::new(
                ThreadId::new(3),
                EventSequence::new(3),
                EventKind::TaskPollFinished,
                runtime_payload(35, Some(1), 10, 0, 1),
            )
            .timestamp(EventTimestamp::from_ticks(19))
            .call_stack(vec![Address::new(20)]),
        ],
        vec![symbol(10, "app::work"), symbol(20, "noise::work")],
    ))
    .unwrap();
    let task_35 = dense_model.runtime().runtimes()[0]
        .tasks()
        .find(|t| t.key().task_id().get() == 35)
        .unwrap();
    assert_eq!(task_35.polls().len(), 1);
    assert_eq!(task_35.polls()[0].events().len(), 3);
    let dense_hide = dense_model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(dense_hide.task_history().histories().len(), 2);
    assert_eq!(dense_hide.selection().tasks.selected, 3);
    let h_701 = &dense_hide.task_history().histories()[0];
    assert_eq!(
        h_701
            .events()
            .iter()
            .map(seismograph_model::task_history::HistoryEvent::operation)
            .collect::<Vec<_>>(),
        [Operation::Allocation, Operation::Deallocation]
    );
    let dense_show_unknown = dense_model
        .filter(&Filter::parse("crate:app", "", true, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(dense_show_unknown.selection().tasks.selected, 4);
    let dense_spawn = dense_model
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Spawn).unwrap())
        .unwrap();
    assert_eq!(dense_spawn.selection().tasks.selected, 2);

    // Exact 65-event capture (tests `div_ceil(64)` vs `div_ceil(65)` at index 64) with sparse out-of-order duplicate history touches.
    let mut exact65 = Vec::new();
    for i in 1..=62_u64 {
        exact65.push(event(i, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(i)), &[20]));
    }
    // Index 62 touches object 20 (history 19), index 63 touches object 10 (history 9), index 64 touches object 10 again (dedup + sort + index 64!).
    exact65.push(event(63, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(20)), &[10]));
    exact65.push(event(64, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(10)), &[10]));
    exact65.push(event(65, EventKind::MutexRelease, EventPayload::Object(ObjectId::new(10)), &[10]));
    assert_eq!(exact65.len(), 65);
    let sparse65 = Model::from_snapshot(snapshot(exact65, vec![symbol(10, "app::work"), symbol(20, "noise::work")]))
        .unwrap()
        .filter(&Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap())
        .unwrap();
    assert_eq!(sparse65.task_history().histories().len(), 2);
    assert_eq!(
        sparse65
            .task_history()
            .histories()
            .iter()
            .map(|h| h.identity().clone())
            .collect::<Vec<_>>(),
        [
            ObjectIdentity::Address(ObjectId::new(10)),
            ObjectIdentity::Address(ObjectId::new(20))
        ]
    );
}
