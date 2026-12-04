// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Run async tasks, blocking tasks, and allocations for a Seismograph showcase.
//!
//! Start the workload:
//!
//! ```text
//! cargo run -p arty --example arty_monitoring
//! ```
//!
//! Start the monitor in another terminal:
//!
//! ```text
//! cargo run -p seismograph_cli -- monitor
//! ```
//!
//! The workload runs until you stop it. The Anvil example check builds the
//! example, prints a skip message, and exits without running the workload.
//!
//! The async workload intentionally sleeps inside selected polls for 50
//! microseconds to 2 milliseconds. This creates visible poll-duration
//! histograms. Do not copy this pattern into production async code because it
//! blocks a worker.

#![forbid(unsafe_code)]

use std::env;
use std::io::{Read as _, Seek as _, Write as _};
use std::sync::OnceLock;
use std::time::Duration;

use arty::task::{Context, JoinError};
use seismograph::recorder::event::{EventClass, EventKind, ObjectId, Record};
use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoOutcome, IoResourceId, IoResourceKind};
use thread_aware::ThreadAware;

rallocator::rallocator!(backend = dynamic, default = snmalloc);

const ASYNC_STEPS: usize = 8;
const ALLOCATIONS_PER_STEP: usize = 64;
const ALLOCATION_SIZE: usize = 8 * 1024;
const BLOCKING_ALLOCATION_COUNT: usize = 32;
const BLOCKING_ALLOCATION_SIZE: usize = 16 * 1024;
const IO_PAYLOAD_SIZE: usize = 64 * 1024;
const SESSION_COUNT: usize = 256;
const ANALYSIS_SAMPLE_COUNT: usize = 250_000;
const MIN_POLL_JITTER_MICROS: u64 = 50;
const POLL_JITTER_RANGE_MICROS: u64 = 1_951;

const ASYNC_STEP_DELAY: Duration = Duration::from_millis(250);
const BLOCKING_TASK_DELAY: Duration = Duration::from_millis(750);
const BLOCKING_ALLOCATION_DELAY: Duration = Duration::from_millis(1_250);
const CYCLE_DELAY: Duration = Duration::from_millis(500);

#[derive(ThreadAware)]
struct CycleSummary {
    allocated_bytes: usize,
    active_sessions: usize,
    cache_hits: usize,
    io_bytes: usize,
    percentile: u64,
}

#[arty::main(workers = 8, monitor = enabled)]
async fn main(cx: Context) -> Result<(), JoinError> {
    if env::var_os("ANVIL_EXAMPLE").is_some() {
        println!("Arty monitoring is an interactive example and does not run during automated builds.");
        return Ok(());
    }

    let mut cycle = 0_u64;

    println!("Arty monitoring showcase started. Open seismograph_cli and select this process.");

    loop {
        cycle += 1;
        let cycle_task = cx
            .scheduler()
            .spawn_anywhere((cx.clone(), cycle), |(cx, cycle)| async move { run_cycle(cx, cycle).await });
        let summary = cycle_task.await??;

        println!(
            "cycle {cycle}: allocated {} KiB, retained {} sessions, cache hits {}, I/O {} KiB, percentile sample {}",
            summary.allocated_bytes / 1024,
            summary.active_sessions,
            summary.cache_hits,
            summary.io_bytes / 1024,
            summary.percentile
        );

        cx.clock().delay(CYCLE_DELAY).await;
    }
}

async fn run_cycle(cx: Context, cycle: u64) -> Result<CycleSummary, JoinError> {
    let allocation_task = cx
        .scheduler()
        .spawn(move |cx| async move { run_allocation_bursts(cx, cycle).await });
    let session_task = cx.scheduler().spawn(move |cx| async move { churn_sessions(cx, cycle).await });
    let cache_task = cx.scheduler().spawn(move |_| async move { run_cache_workload(cycle) });
    let analysis_task = cx.scheduler().spawn_blocking(move || run_blocking_analysis(cycle));
    let blocking_allocation_task = cx.scheduler().spawn_blocking(move || run_blocking_allocations(cycle));
    let io_task = cx.scheduler().spawn_blocking(move || run_file_io(cycle));

    Ok(CycleSummary {
        allocated_bytes: allocation_task.await? + blocking_allocation_task.await?,
        active_sessions: session_task.await?,
        cache_hits: cache_task.await?,
        io_bytes: io_task.await?,
        percentile: analysis_task.await?,
    })
}

async fn run_allocation_bursts(cx: Context, cycle: u64) -> usize {
    let mut allocated_bytes = 0;

    for step in 0..ASYNC_STEPS {
        simulate_poll_work(cycle, u64::try_from(step).expect("ASYNC_STEPS fits in u64"));
        let fill = wrapping_byte(cycle.wrapping_add(u64::try_from(step).expect("ASYNC_STEPS fits in u64")));
        let payloads: Vec<_> = (0..ALLOCATIONS_PER_STEP)
            .map(|allocation| {
                vec![fill.wrapping_add(u8::try_from(allocation).expect("ALLOCATIONS_PER_STEP is smaller than 256")); ALLOCATION_SIZE]
            })
            .collect();
        allocated_bytes += payloads.iter().map(Vec::len).sum::<usize>();

        cx.clock().delay(ASYNC_STEP_DELAY).await;
        std::hint::black_box(payloads);
    }

    allocated_bytes
}

async fn churn_sessions(cx: Context, cycle: u64) -> usize {
    let mut sessions: Vec<_> = (0..SESSION_COUNT).map(|session| format!("session-{cycle}-{session}")).collect();

    simulate_poll_work(cycle, 100);
    cx.clock().delay(ASYNC_STEP_DELAY).await;
    sessions.retain(|session| session.len().is_multiple_of(2));
    simulate_poll_work(cycle, 101);
    cx.clock().delay(ASYNC_STEP_DELAY).await;

    sessions.len()
}

fn run_blocking_analysis(cycle: u64) -> u64 {
    let mut samples: Vec<_> = (0..ANALYSIS_SAMPLE_COUNT as u64)
        .map(|sample| sample.wrapping_mul(31).wrapping_add(cycle) % 10_000)
        .collect();
    samples.sort_unstable();

    std::thread::sleep(BLOCKING_TASK_DELAY);

    samples[samples.len() * 95 / 100]
}

fn run_blocking_allocations(cycle: u64) -> usize {
    let allocations: Vec<_> = (0..BLOCKING_ALLOCATION_COUNT)
        .map(|allocation| {
            let fill = wrapping_byte(cycle.wrapping_add(u64::try_from(allocation).expect("BLOCKING_ALLOCATION_COUNT fits in u64")));
            vec![fill; BLOCKING_ALLOCATION_SIZE].into_boxed_slice()
        })
        .collect();
    let allocated_bytes = allocations.iter().map(|allocation| allocation.len()).sum();

    std::thread::sleep(BLOCKING_ALLOCATION_DELAY);
    std::hint::black_box(allocations);

    allocated_bytes
}

fn run_cache_workload(cycle: u64) -> usize {
    simulate_poll_work(cycle, 200);
    let tier = ObjectId::new(0x6172_7479_2d63_6163);
    let key = cycle % 4;
    let mut cache = std::collections::HashMap::new();

    record_cache(tier, EventKind::CacheMiss);
    let value = vec![key as u8; 4 * 1024];
    record_cache(tier, EventKind::CacheComputeSucceeded);
    cache.insert(key, value);
    record_cache(tier, EventKind::CacheInserted);

    let hits = usize::from(cache.contains_key(&key));
    if hits != 0 {
        record_cache(tier, EventKind::CacheHit);
    }

    if cycle.is_multiple_of(4) && cache.remove(&key).is_some() {
        record_cache(tier, EventKind::CacheEvicted);
    }

    hits
}

fn simulate_poll_work(cycle: u64, phase: u64) {
    let mixed = cycle.wrapping_mul(137).wrapping_add(phase.wrapping_mul(577));
    let micros = MIN_POLL_JITTER_MICROS + mixed % POLL_JITTER_RANGE_MICROS;
    std::thread::sleep(Duration::from_micros(micros));
}

fn record_cache(tier: ObjectId, kind: EventKind) {
    seismograph::record(EventClass::Cache, || Some(Record::object_measurement(kind, tier, 0)));
}

fn run_file_io(cycle: u64) -> usize {
    static RESOURCE: OnceLock<IoResourceId> = OnceLock::new();
    static BUFFER: OnceLock<BufferId> = OnceLock::new();

    let resource_id = *RESOURCE.get_or_init(IoResourceId::allocate);
    let buffer_id = *BUFFER.get_or_init(BufferId::allocate);
    let temporary = match tempfile::Builder::new().prefix("arty-monitoring-").tempdir() {
        Ok(directory) => directory,
        Err(error) => {
            eprintln!("monitoring showcase temporary-directory creation failed: {error}");
            return 0;
        }
    };
    let mut file = match tempfile::Builder::new().prefix("payload-").tempfile_in(temporary.path()) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("monitoring showcase temporary-file creation failed: {error}");
            return 0;
        }
    };
    let payload = vec![wrapping_byte(cycle); IO_PAYLOAD_SIZE];
    let write_operation = IoOperationId::allocate();
    record_io(
        EventKind::IoWriteStarted,
        io_event(write_operation, resource_id, buffer_id, payload.len(), 0, IoOutcome::Pending),
    );
    let written = match file.as_file_mut().write_all(&payload) {
        Ok(()) => payload.len(),
        Err(error) => {
            eprintln!("monitoring showcase file write failed: {error}");
            0
        }
    };
    record_io(
        EventKind::IoWriteFinished,
        io_event(
            write_operation,
            resource_id,
            buffer_id,
            payload.len(),
            written,
            if written == payload.len() {
                IoOutcome::Success
            } else {
                IoOutcome::Error
            },
        ),
    );

    let read_operation = IoOperationId::allocate();
    record_io(
        EventKind::IoReadStarted,
        io_event(read_operation, resource_id, buffer_id, payload.len(), 0, IoOutcome::Pending),
    );
    let mut read_buffer = Vec::with_capacity(payload.len());
    let read = match file
        .as_file_mut()
        .rewind()
        .and_then(|()| file.as_file_mut().read_to_end(&mut read_buffer))
    {
        Ok(read) => read,
        Err(error) => {
            eprintln!("monitoring showcase file read failed: {error}");
            0
        }
    };
    record_io(
        EventKind::IoReadFinished,
        io_event(
            read_operation,
            resource_id,
            buffer_id,
            payload.len(),
            read,
            if read == payload.len() {
                IoOutcome::Success
            } else {
                IoOutcome::Error
            },
        ),
    );

    written.saturating_add(read)
}

fn io_event(
    operation_id: IoOperationId,
    resource_id: IoResourceId,
    buffer_id: BufferId,
    requested_bytes: usize,
    completed_bytes: usize,
    outcome: IoOutcome,
) -> IoEvent {
    IoEvent {
        operation_id,
        resource_id,
        buffer_id: Some(buffer_id),
        requested_bytes: u64::try_from(requested_bytes).unwrap_or(u64::MAX),
        completed_bytes: u64::try_from(completed_bytes).unwrap_or(u64::MAX),
        buffer_len: u64::try_from(requested_bytes).unwrap_or(u64::MAX),
        buffer_span_count: 1,
        resource_kind: IoResourceKind::File,
        outcome,
    }
}

fn record_io(kind: EventKind, event: IoEvent) {
    seismograph::record(EventClass::Io, || Some(Record::io(kind, event)));
}

const fn wrapping_byte(value: u64) -> u8 {
    value.to_le_bytes()[0]
}
