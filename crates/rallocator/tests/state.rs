// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native inventory and collaborative observation end-to-end regression.

use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use GLOBAL as Rallocator;
use seismograph::recorder::{Configuration, Policy, without_recording};
use seismograph_rallocator::native::{ObservationSource, Snapshot};

rallocator::rallocator!(backend = snmalloc);

static RECORDING: Mutex<()> = Mutex::new(());

struct Recording {
    _lock: MutexGuard<'static, ()>,
}

impl Recording {
    fn acquire() -> Self {
        // Recorder state and spawned observation workers stay under one exclusive scope.
        Self {
            _lock: RECORDING.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // Restore recorder state before the mutex guard releases.
        seismograph::recorder(Configuration::default());
    }
}

fn run_with_fresh_inventory(name: &str) -> bool {
    if std::env::var("RALLOCATOR_STATE_TEST").as_deref() == Ok(name) {
        return false;
    }
    // Published owners persist after a test's recorder is stopped. A mutex
    // cannot give another test fresh inventory, so isolate the global state.
    let output = std::process::Command::new(std::env::current_exe().expect("native test executable must be available for isolation"))
        .args(["--exact", name, "--nocapture"])
        .env("RALLOCATOR_STATE_TEST", name)
        .output()
        .expect("native test harness must be able to launch an isolated inventory test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    true
}

#[expect(clippy::unwrap_used, clippy::panic, reason = "The test fixture requires readable snmalloc state")]
fn capture() -> Snapshot {
    let snapshot = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).expect("capture native snapshot");
    without_recording(|| {
        let decoded = seismograph::snapshot::decode(snapshot.as_bytes()).expect("decode Seismograph snapshot");
        let source = decoded
            .sources
            .iter()
            .find(|source| source.id == seismograph_rallocator::source::ID)
            .expect("native allocator source is registered");
        assert_eq!(source.schema_version, seismograph_rallocator::snapshot::SCHEMA_VERSION);
        let snapshot = seismograph_rallocator::snapshot::decode(&source.data).unwrap();
        let seismograph_rallocator::snapshot::BackendState::Snmalloc(state) = snapshot.backend else {
            panic!("snmalloc must publish snmalloc state")
        };
        (snapshot.header, state).into()
    })
}

fn wait_for(progress: &AtomicU8, value: u8) {
    let started = Instant::now();
    loop {
        let observed = progress.load(Ordering::Acquire);
        assert_ne!(
            observed,
            u8::MAX,
            "inventory worker exited before completing the requested operation"
        );
        if observed >= value {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "inventory worker did not report progress"
        );
        std::thread::yield_now();
    }
}

struct SignalOnDrop<'a>(&'a AtomicU8, u8);

impl Drop for SignalOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(self.1, Ordering::Release);
    }
}

/// Marks the completion command that follows the worker's active phases.
const STOP_WORKER: u8 = 3;

/// Stops and joins one worker before the recorder scope ends.
struct WorkerGuard {
    /// Sends the worker's terminal command during cleanup.
    command: Arc<AtomicU8>,
    /// Represents an active worker until either explicit or guarded joining consumes it.
    worker: Option<JoinHandle<()>>,
}

impl WorkerGuard {
    /// Owns a worker and the command used to request its termination.
    fn new(command: Arc<AtomicU8>, worker: JoinHandle<()>) -> Self {
        Self {
            command,
            worker: Some(worker),
        }
    }

    /// Requests termination and returns the worker's explicit join result.
    fn join(&mut self) -> std::thread::Result<()> {
        self.command.store(STOP_WORKER, Ordering::Release);
        self.worker.take().map_or(Ok(()), JoinHandle::join)
    }
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let result = self.join();
        if !std::thread::panicking()
            && let Err(panic) = result
        {
            std::panic::resume_unwind(panic);
        }
    }
}

#[test]
fn warmed_snapshot_capture_does_not_grow_backend_reservations() {
    if run_with_fresh_inventory("warmed_snapshot_capture_does_not_grow_backend_reservations") {
        return;
    }
    let _recording = Recording::acquire();
    seismograph::recorder(Configuration::default().allocations(Policy::enabled()));
    let retained = vec![0x5a; 8192];
    let reservations = |state: Snapshot| (state.global.reserved_bytes, state.global.pagemap_reserved_bytes);
    for _ in 0..4 {
        drop(capture());
    }
    let before = reservations(capture());
    let recording = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
    let after = reservations(capture());
    assert_eq!(after, before);
    assert_eq!(retained, vec![0x5a; 8192]);
    drop(recording);
}

#[test]
fn owners_created_off_remain_visible_and_only_participants_publish() {
    if run_with_fresh_inventory("owners_created_off_remain_visible_and_only_participants_publish") {
        return;
    }
    let _recording = Recording::acquire();
    seismograph::recorder(Configuration::default());
    seismograph_rallocator::native::set_publication_enabled(true);
    let command = Arc::new(AtomicU8::new(0));
    let progress = Arc::new(AtomicU8::new(0));
    let worker_command = Arc::clone(&command);
    let worker_progress = Arc::clone(&progress);
    let worker = std::thread::spawn(move || {
        let _exited = SignalOnDrop(&worker_progress, u8::MAX);
        let layout = Layout::from_size_align(17023, 128).unwrap();
        // SAFETY: The nonzero allocation is checked and freed once with its layout.
        let pointer = unsafe { Rallocator.alloc(layout) };
        assert!(!pointer.is_null());
        worker_progress.store(1, Ordering::Release);
        let mut handled = 0;
        loop {
            let requested = worker_command.load(Ordering::Acquire);
            if requested == STOP_WORKER {
                break;
            }
            if requested == handled {
                // Quiet owners need not occupy a CPU while the collector captures snapshots.
                std::thread::park_timeout(Duration::from_millis(1));
                continue;
            }
            let active_layout = Layout::from_size_align(513, 16).unwrap();
            // SAFETY: Each checked allocation is freed once using its original layout.
            let active = unsafe { Rallocator.alloc(active_layout) };
            assert!(!active.is_null());
            // SAFETY: The still-live allocation belongs to this allocator and layout.
            unsafe { Rallocator.dealloc(active, active_layout) };
            handled = requested;
            worker_progress.store(requested + 1, Ordering::Release);
        }
        // SAFETY: The original allocation remains live throughout the worker.
        unsafe { Rallocator.dealloc(pointer, layout) };
    });
    // The worker guard is newer than the recorder guard, so joining happens before recorder restoration.
    let mut worker = WorkerGuard::new(Arc::clone(&command), worker);
    wait_for(&progress, 1);
    let before = capture();
    assert!(before.owners_complete);
    assert!(before.owners.iter().any(|owner| owner.leased && owner.observation.is_none()));

    seismograph::recorder(Configuration::default().allocations(Policy::enabled()));
    let quiet = capture();
    // Thread names and ownership are learned only from contributors, not invented for quiet leases.
    assert!(
        quiet
            .owners
            .iter()
            .any(|owner| { owner.leased && owner.source == ObservationSource::Unobserved && owner.observation.is_none() })
    );
    command.store(1, Ordering::Release);
    wait_for(&progress, 2);
    let active = capture();
    let contributed = active
        .owners
        .iter()
        .find(|owner| {
            owner.leased
                && owner.source == ObservationSource::Published
                && owner.observation.is_some_and(|state| {
                    state.generation == owner.generation && state.session_id == active.session_id && state.round == active.round
                })
        })
        .unwrap();
    let observation = contributed.observation.unwrap();
    assert!(observation.thread_id != 0);
    assert!(observation.classes.iter().any(|class| class.observed_slabs != 0));
    assert!(
        observation
            .classes
            .windows(2)
            .all(|pair| pair[0].object_bytes < pair[1].object_bytes)
    );
    let owner_id = contributed.id;

    // Publication disabled still permits allocation/free events and inventory captures.
    seismograph_rallocator::native::set_publication_enabled(false);
    command.store(2, Ordering::Release);
    wait_for(&progress, 3);
    let disabled = capture();
    let old = disabled.owners.iter().find(|owner| owner.id == owner_id).unwrap();
    assert_eq!(old.observation.unwrap().round, observation.round);
    assert!(!disabled.publication_enabled);

    worker.join().unwrap();
    seismograph::recorder(Configuration::default());
    let returned = capture();
    let owner = returned.owners.iter().find(|owner| owner.id == owner_id).unwrap();
    assert!(!owner.leased);
    assert_eq!(owner.source, ObservationSource::IdleInspection);
    assert_eq!(owner.observation.unwrap().generation, owner.generation);
    assert!(owner.generation > observation.generation);
    seismograph_rallocator::native::set_publication_enabled(true);
}

#[test]
fn concurrent_collection_reads_published_copies_not_mutating_cores() {
    if run_with_fresh_inventory("concurrent_collection_reads_published_copies_not_mutating_cores") {
        return;
    }
    let _recording = Recording::acquire();
    seismograph_rallocator::native::set_publication_enabled(true);
    seismograph::recorder(Configuration::default().allocations(Policy::enabled()));
    let stop = Arc::new(AtomicU8::new(0));
    std::thread::scope(|scope| {
        // This guard must unwind before the scope waits for its workers.
        let _stop_workers = SignalOnDrop(&stop, 1);
        for lane in 0..4 {
            let stop = Arc::clone(&stop);
            scope.spawn(move || {
                let _exited = SignalOnDrop(&stop, 1);
                let mut iteration = 0;
                while stop.load(Ordering::Acquire) == 0 {
                    let layout = Layout::from_size_align(17 + ((iteration + lane) % 8) * 513, 16).unwrap();
                    // SAFETY: The nonzero allocation is checked before payload access and release.
                    let pointer = unsafe { Rallocator.alloc(layout) };
                    assert!(!pointer.is_null());
                    // SAFETY: The whole requested region remains exclusively owned by this worker.
                    unsafe { pointer.write_bytes(37, layout.size()) };
                    // SAFETY: The worker releases its live allocation exactly once with the original layout.
                    unsafe { Rallocator.dealloc(pointer, layout) };
                    iteration += 1;
                }
            });
        }
        for _ in 0..20 {
            let state = capture();
            assert!(state.owners_complete);
            assert_eq!(state.owner_count, state.owners.len() as u64);
            for owner in &state.owners {
                assert_eq!(owner.leased, owner.generation & 1 != 0);
                if let Some(observation) = owner.observation {
                    assert!(observation.captured_nanos <= state.captured_nanos);
                    assert!(
                        observation
                            .classes
                            .iter()
                            .all(|class| { class.object_bytes > 0 && class.slab_bytes >= class.object_bytes && class.capacity > 0 })
                    );
                }
            }
        }
        stop.store(1, Ordering::Release);
    });
}
