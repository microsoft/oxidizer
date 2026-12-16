// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Seismograph integration for buffer and view shapes.

use std::sync::{LazyLock, Mutex, MutexGuard};

use bytesbuf::mem::GlobalPool;
use bytesbuf::{BytesBuf, BytesView};
use new_zealand::nz;

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);
static RECORDER: Mutex<()> = Mutex::new(());

/// Serializes recorder configuration and restores it before another test can access it.
struct RecorderGuard {
    _guard: MutexGuard<'static, ()>,
}

impl RecorderGuard {
    fn new() -> Self {
        // A prior assertion may panic while another guard owns this lock; the
        // recorder is restored by this guard before the lock can be released.
        let guard = RECORDER.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Self { _guard: guard }
    }
}

impl Drop for RecorderGuard {
    fn drop(&mut self) {
        // The mutex remains held until this field is dropped after this method.
        seismograph::recorder(seismograph::recorder::Configuration::default());
    }
}

bytesbuf_testing::define_test_memory!();

use test_memory::TestMemory;

#[test]
fn seismograph_identity_follows_consumed_data() {
    use seismograph_io::Buffer;

    let memory = &*MEMORY;
    let mut buffer = memory.reserve(16);
    buffer.put_slice(*b"abcd");
    let original_id = buffer.recording_state().id();

    let view = buffer.consume(2);
    let cloned = view.clone();

    assert_eq!(view.recording_state().id(), original_id);
    assert_ne!(buffer.recording_state().id(), original_id);
    assert_ne!(cloned.recording_state().id(), original_id);
    assert_ne!(view.range(..1).recording_state().id(), original_id);
}

#[test]
fn seismograph_recording_state_reports_exact_buffer_shape() {
    use seismograph_io::Buffer;

    let memory = TestMemory::with_block_size(nz!(4));
    let mut buffer = memory.reserve(8);
    buffer.put_slice(*b"abcdef");

    let state = buffer.recording_state();
    assert_eq!((state.len(), state.span_count()), (6, 2));

    let empty = BytesBuf::new();
    let state = empty.recording_state();
    assert_eq!((state.len(), state.span_count()), (0, 0));
}

#[test]
fn seismograph_io_recording_is_gated_and_captures_buffer_state_delta() {
    use seismograph::recorder::event::EventKind;
    use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
    use seismograph::snapshot::{EventBufferDisposition, SnapshotOptions};
    use seismograph_io::{Buffer, IoOutcome, IoResourceKind, Operation, Resource};

    let _recorder = RecorderGuard::new();
    let release = SnapshotOptions::default().event_buffers(EventBufferDisposition::Release);
    let memory = TestMemory::with_block_size(nz!(4));
    let mut buffer = memory.reserve(8);
    buffer.put_slice(*b"abcdef");
    let resource = Resource::new(IoResourceKind::Other);

    seismograph::recorder(Configuration::default());
    seismograph::snapshot(release).unwrap();
    let disabled = Operation::write_started(&resource, 2, || buffer.recording_state());
    assert!(!disabled.was_recorded());
    disabled.finish(0, IoOutcome::Canceled, || buffer.recording_state());
    let snapshot = seismograph::snapshot(release).unwrap();
    let disabled_events = seismograph::snapshot::decode(snapshot.as_bytes()).unwrap().events;
    assert_eq!(
        (
            disabled_events.total_events,
            disabled_events.lost_events,
            disabled_events.threads.len(),
            disabled_events.events.len(),
        ),
        (0, 0, 0, 0)
    );

    seismograph::recorder(
        Configuration::default()
            .io(Policy::enabled())
            .event_capacity_per_thread(EventBufferCapacity::new(64)),
    );
    let initial_state = buffer.recording_state();
    let operation = Operation::write_started(&resource, 2, || buffer.recording_state());
    buffer.put_slice(*b"gh");
    operation.finish(2, IoOutcome::Success, || buffer.recording_state());

    let snapshot = seismograph::snapshot(release).unwrap();
    let events = seismograph::snapshot::decode(snapshot.as_bytes()).unwrap().events;
    let io = events
        .events
        .iter()
        .map(|event| (event.kind, event.io().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        (
            events.total_events,
            events.lost_events,
            events.threads.len(),
            io.iter()
                .map(|(kind, event)| (*kind, event.buffer_id, event.buffer_len, event.buffer_span_count))
                .collect::<Vec<_>>(),
        ),
        (
            2,
            0,
            1,
            vec![
                (
                    EventKind::IoWriteStarted,
                    initial_state.id(),
                    initial_state.len(),
                    initial_state.span_count(),
                ),
                (EventKind::IoWriteFinished, initial_state.id(), 8, 2),
            ],
        )
    );
}

#[test]
fn append_preserves_identity_when_only_one_view_has_data() {
    use seismograph_io::Buffer;

    let memory = TestMemory::new();
    let mut populated = BytesView::copied_from_slice(b"Hello", &memory);
    let populated_id = populated.recording_state().id();
    populated.append(BytesView::new());

    let mut empty = BytesView::new();
    let transferred = BytesView::copied_from_slice(b"world", &memory);
    let transferred_id = transferred.recording_state().id();
    empty.append(transferred);

    assert_eq!(
        (populated.recording_state().id(), empty.recording_state().id()),
        (populated_id, transferred_id)
    );
}
