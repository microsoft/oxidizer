// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator-backed capture cleanup through source failure and unwinding.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use seismograph::snapshot::{SnapshotContext, SnapshotOptions, Source, SourceData, SourceId};

#[cfg(not(miri))]
rallocator::rallocator!(backend = snmalloc);

static MODE: AtomicUsize = AtomicUsize::new(0);
static CACHE: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static SOURCE: Source = Source::new(SourceId::new(0x534f_554e_444e_4553), "failure-recovery", 1, capture);
static RECORDING: Mutex<()> = Mutex::new(());

struct Recording {
    _lock: MutexGuard<'static, ()>,
}

impl Recording {
    fn acquire() -> Self {
        // The guard excludes recorder changes through failure, panic, and recovery captures.
        Self {
            _lock: RECORDING.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // Restore recorder state before the mutex guard releases.
        seismograph::recorder(seismograph::recorder::Configuration::default());
    }
}

#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "the test source deliberately injects failure and an owned panic"
)]
fn capture(_context: SnapshotContext<'_>) -> Result<SourceData, seismograph::Error> {
    *CACHE.lock().unwrap() = Some(vec![0x5a; 16_384]);
    match MODE.load(Ordering::Relaxed) {
        0 => Err(seismograph::Error::new("injected source failure")),
        1 => std::panic::panic_any(String::from("injected owned source panic")),
        _ => {
            let mut data = SourceData::zeroed(4)?;
            data.as_mut_bytes().copy_from_slice(b"pass");
            Ok(data)
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "uses native snmalloc VM reservations and CPU prefetch instructions that have no Miri backend; native allocator suites and Linux cargo careful retain this capture path"
)]
fn allocator_backed_capture_recovers_after_source_error_and_panic() {
    let _recording = Recording::acquire();
    let retained = vec![0xa5; 32_768];
    seismograph::snapshot::register_source(&SOURCE);
    seismograph::recorder(seismograph::recorder::Configuration::default().allocations(seismograph::recorder::Policy::enabled()));
    for (mode, message) in [(0, "injected source failure"), (1, "source panicked")] {
        MODE.store(mode, Ordering::Relaxed);
        let error = seismograph::snapshot(SnapshotOptions::default()).unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
        let cache = CACHE.lock().unwrap().take().unwrap();
        assert_eq!(cache, vec![0x5a; 16_384]);
        drop(cache);
        assert_eq!(retained, vec![0xa5; 32_768]);
    }
    MODE.store(2, Ordering::Relaxed);
    let recording = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    let decoded = seismograph::snapshot::decode(recording.as_bytes()).unwrap();
    assert_eq!(
        decoded
            .sources
            .iter()
            .find(|source| source.id == SourceId::new(0x534f_554e_444e_4553))
            .unwrap()
            .data,
        b"pass"
    );
    let native = decoded
        .sources
        .iter()
        .find(|source| source.id == seismograph_rallocator::source::ID)
        .unwrap();
    assert_eq!(native.schema_version, seismograph_rallocator::snapshot::SCHEMA_VERSION);
    let snapshot = seismograph_rallocator::snapshot::decode(&native.data).unwrap();
    let seismograph_rallocator::snapshot::BackendState::Snmalloc(state) = snapshot.backend else {
        panic!("snmalloc must publish snmalloc state")
    };
    assert!(state.global.local_limit_bytes > 0);
    assert_eq!(CACHE.lock().unwrap().take().unwrap(), vec![0x5a; 16_384]);
    drop(retained);
    seismograph::recorder(seismograph::recorder::Configuration::default());
    seismograph::snapshot(SnapshotOptions::default()).unwrap();
    CACHE.lock().unwrap().take();
}
