// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Benchmarks `Model::from_snapshot` and `Model::filter` on a mixed multi-domain snapshot.

#![expect(clippy::unwrap_used, reason = "benchmark setup uses unwrap for concise fixture construction")]
#![expect(clippy::too_many_lines, reason = "single self-contained fixture covers every model domain")]

use std::hint::black_box;
use std::time::Duration;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use seismograph::Location;
use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};
use seismograph::recorder::event::{
    Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
};
use seismograph::recorder::io::{IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
use seismograph::recorder::thread::{ThreadId, ThreadLog};
use seismograph::recorder::{Policies, Policy};
use seismograph::snapshot::{DecodedSnapshot, Symbol};
use seismograph_model::Model;
use seismograph_model::filter::{Filter, RuntimeStackMode};

rallocator::rallocator!(backend = snmalloc);

const FROM_SNAPSHOT: &str = "seismograph_model_build/from_snapshot";
const FILTER: &str = "seismograph_model_build/filter";
const EXTERNAL: &str = "seismograph_model_build/external";

fn build_mixed_snapshot() -> DecodedSnapshot {
    const THREADS: u64 = 8;
    const SYMBOL_COUNT: u64 = 160;
    const STACK_COUNT: usize = 200;
    const CYCLES: u64 = 1_500;

    let mut symbols = Vec::with_capacity(usize::try_from(SYMBOL_COUNT).unwrap());
    for idx in 1..=SYMBOL_COUNT {
        let mut sym = Symbol::new(Address::new(0x1000_0000 + idx * 0x10));
        sym.name = Some(match idx % 4 {
            0 => format!("<app::service::Handler<alloc::vec::Vec<u8>> as tower::Service<http::Request>>::call_{idx}::h0123456789abcdef"),
            1 => format!("worker::pool::dispatch_{idx}::habcdef0123456789"),
            2 => format!("storage::io::transfer_{idx}::hdeadbeefcafebabe"),
            _ => format!("runtime::executor::poll_task_{idx}::h1122334455667788"),
        });
        symbols.push(sym);
    }

    let stacks: Vec<Vec<Address>> = (0..STACK_COUNT)
        .map(|s| {
            (0..8_u64)
                .map(|depth| {
                    let sym_idx = ((s as u64).wrapping_mul(7).wrapping_add(depth * 13) % SYMBOL_COUNT) + 1;
                    Address::new(0x1000_0000 + sym_idx * 0x10)
                })
                .collect()
        })
        .collect();

    let mut thread_logs = Vec::with_capacity(usize::try_from(THREADS).unwrap());
    for tid in 1..=THREADS {
        let mut log = ThreadLog::new(ThreadId::new(tid));
        log.name = format!("worker-{tid}");
        thread_logs.push(log);
    }

    let mut events = Vec::with_capacity(24_000);
    let mut seq_by_thread = [0_u64; 8];
    let mut tick = 1_000_u64;
    let runtime_id = RuntimeId::from_raw(1).unwrap();

    let mut push_event = |tid: u64, kind: EventKind, payload: EventPayload, stack_idx: usize, location: Option<Location>| {
        let slot = usize::try_from(tid - 1).unwrap();
        seq_by_thread[slot] += 1;
        tick += 125;
        let mut ev = Event::new(ThreadId::new(tid), EventSequence::new(seq_by_thread[slot]), kind, payload)
            .timestamp(EventTimestamp::from_ticks(tick))
            .call_stack(stacks[stack_idx % STACK_COUNT].clone());
        if let Some(loc) = location {
            ev = ev.location(loc);
        }
        events.push(ev);
    };

    let alloc_loc = Location::new("crates/app/src/service.rs", 42, 9);
    let lock_loc = Location::new("crates/app/src/state.rs", 108, 17);
    let task_loc = Location::new("crates/app/src/worker.rs", 77, 5);

    for cycle in 0..CYCLES {
        let tid = (cycle % THREADS) + 1;
        let other_tid = ((cycle + 3) % THREADS) + 1;
        let task_id = cycle + 1;
        let alloc_id = AllocationId::new(cycle + 1);
        let addr = Address::new(0x4000_0000 + cycle * 64);
        let stack_idx = usize::try_from(cycle).unwrap();

        // Spawn + poll task with nested allocation and mutex events.
        push_event(
            tid,
            EventKind::TaskSpawned,
            EventPayload::Runtime(RuntimeEvent::new(runtime_id).subject_id(task_id)),
            stack_idx,
            Some(task_loc.clone()),
        );
        push_event(
            tid,
            EventKind::TaskReady,
            EventPayload::Runtime(RuntimeEvent::new(runtime_id).subject_id(task_id)),
            stack_idx + 1,
            None,
        );
        push_event(
            tid,
            EventKind::TaskPollStarted,
            EventPayload::Runtime(RuntimeEvent::new(runtime_id).subject_id(task_id)),
            stack_idx + 2,
            None,
        );

        // Allocation inside poll.
        push_event(
            tid,
            EventKind::Allocation,
            EventPayload::Allocation(
                Allocation::new(alloc_id, EventThreadId::new(tid), HeapId::new(1), HeapKind::General, addr)
                    .size(256 + (cycle % 16) * 64)
                    .alignment(16),
            ),
            stack_idx + 3,
            Some(alloc_loc.clone()),
        );

        // Contended mutex + Arc clone/drop across threads.
        let mutex_obj = ObjectId::new(100 + (cycle % 32));
        push_event(
            tid,
            EventKind::MutexContention,
            EventPayload::Object(mutex_obj),
            stack_idx + 4,
            Some(lock_loc.clone()),
        );
        let arc_obj = ObjectId::new(500 + (cycle % 64));
        push_event(tid, EventKind::ArcCreate, EventPayload::Object(arc_obj), stack_idx + 5, None);
        push_event(tid, EventKind::ArcClone, EventPayload::Object(arc_obj), stack_idx + 6, None);

        push_event(
            tid,
            EventKind::TaskPollFinished,
            EventPayload::Runtime(RuntimeEvent::new(runtime_id).subject_id(task_id).value_1(1)),
            stack_idx + 7,
            None,
        );
        push_event(
            tid,
            EventKind::TaskCompleted,
            EventPayload::Runtime(RuntimeEvent::new(runtime_id).subject_id(task_id)),
            stack_idx + 8,
            None,
        );

        // Cross-thread deallocation and Arc drop.
        push_event(
            other_tid,
            EventKind::Deallocation,
            EventPayload::Allocation(
                Allocation::new(alloc_id, EventThreadId::new(other_tid), HeapId::new(1), HeapKind::General, addr)
                    .size(256 + (cycle % 16) * 64)
                    .alignment(16),
            ),
            stack_idx + 9,
            None,
        );
        push_event(other_tid, EventKind::ArcDrop, EventPayload::Object(arc_obj), stack_idx + 10, None);

        // Paired I/O operation.
        let io_op = IoOperationId::from_raw(cycle + 1).unwrap();
        let io_res = IoResourceId::from_raw((cycle % 16) + 1).unwrap();
        push_event(
            tid,
            EventKind::IoReadStarted,
            EventPayload::Io(IoEvent::new(io_op, io_res, IoResourceKind::File, IoOutcome::Pending).requested_bytes(4096)),
            stack_idx + 11,
            None,
        );
        push_event(
            tid,
            EventKind::IoReadFinished,
            EventPayload::Io(
                IoEvent::new(io_op, io_res, IoResourceKind::File, IoOutcome::Success)
                    .requested_bytes(4096)
                    .completed_bytes(4096),
            ),
            stack_idx + 12,
            None,
        );

        // Cache hit/miss.
        let cache_tier = ObjectId::new(1 + (cycle % 4));
        let cache_kind = if cycle % 5 == 0 {
            EventKind::CacheMiss
        } else {
            EventKind::CacheHit
        };
        push_event(
            tid,
            cache_kind,
            EventPayload::Numeric(NumericEvent::new(cache_tier).value(1)),
            stack_idx + 13,
            None,
        );
    }

    for (idx, log) in thread_logs.iter_mut().enumerate() {
        log.total_events = seq_by_thread[idx];
    }

    let mut snapshot = DecodedSnapshot::new();
    snapshot.capture_duration = Duration::from_millis(50);
    snapshot.events = {
        let mut evs = Events::new();
        evs.clock = EventClock::ProcessMonotonic;
        evs.total_events = u64::try_from(events.len()).unwrap();
        evs.recording = Policies::new().runtime_tasks(Policy::enabled());
        evs.threads = thread_logs;
        evs.events = events;
        evs
    };
    snapshot.symbols = symbols;
    snapshot
}

fn bench_from_snapshot(c: &mut Criterion) {
    let template = build_mixed_snapshot();
    let filter = Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap();

    let mut group = c.benchmark_group(FROM_SNAPSHOT);
    group.sample_size(20);
    group.bench_function("mixed_21k", |b| {
        b.iter_batched(
            || template.clone(),
            |snapshot| black_box(Model::from_snapshot(snapshot).unwrap()),
            BatchSize::LargeInput,
        );
    });
    group.bench_function("mixed_21k_then_filter", |b| {
        b.iter_batched(
            || template.clone(),
            |snapshot| {
                let model = Model::from_snapshot(snapshot).unwrap();
                black_box(model.filter(&filter).unwrap())
            },
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

fn bench_filter(c: &mut Criterion) {
    let model = Model::from_snapshot(build_mixed_snapshot()).unwrap();
    let filter_event = Filter::parse("crate:app", "", false, RuntimeStackMode::Event).unwrap();
    let filter_spawn = Filter::parse("crate:app", "", false, RuntimeStackMode::Spawn).unwrap();
    // Warm up any lazy filter index before measuring cached filter cost.
    black_box(model.filter(&filter_event).unwrap());

    let mut group = c.benchmark_group(FILTER);
    group.sample_size(20);
    group.bench_function("cached_event_mode", |b| {
        b.iter(|| black_box(model.filter(&filter_event).unwrap()));
    });
    group.bench_function("cached_spawn_mode", |b| {
        b.iter(|| black_box(model.filter(&filter_spawn).unwrap()));
    });
    group.finish();
}

fn bench_external_snapshot(c: &mut Criterion) {
    let Ok(path) = std::env::var("SEISMOGRAPH_BENCH_SNAPSHOT") else {
        return;
    };
    let bytes = std::fs::read(&path).expect("SEISMOGRAPH_BENCH_SNAPSHOT must point to a readable snapshot file");
    let template = seismograph::snapshot::decode(&bytes).expect("SEISMOGRAPH_BENCH_SNAPSHOT must decode cleanly");
    let filter_event = Filter::parse("crate:arty_monitoring", "", false, RuntimeStackMode::Event).unwrap();

    let mut group = c.benchmark_group(EXTERNAL);
    group.sample_size(10);
    group.bench_function("from_snapshot", |b| {
        b.iter_batched(
            || template.clone(),
            |snapshot| black_box(Model::from_snapshot(snapshot).unwrap()),
            BatchSize::LargeInput,
        );
    });
    let model = Model::from_snapshot(template).unwrap();
    black_box(model.filter(&filter_event).unwrap());
    group.bench_function("filter_cached_event_mode", |b| {
        b.iter(|| black_box(model.filter(&filter_event).unwrap()));
    });
    group.finish();
}

criterion_group!(benches, bench_from_snapshot, bench_filter, bench_external_snapshot);
criterion_main!(benches);
