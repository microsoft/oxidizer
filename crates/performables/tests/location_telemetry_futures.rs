// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Caller source-location tracking for futures channel adapters.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::pin::Pin;
use std::sync::Mutex as StdMutex;
use std::task::{Context, Poll, Waker};

use futures_core::Stream;
use futures_sink::Sink;
use performables::sync::channel::bounded;
use seismograph::recorder::event::{Event, EventKind};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};

static RECORDING: StdMutex<()> = StdMutex::new(());

struct RecordingGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl RecordingGuard {
    fn start() -> Self {
        let lock = RECORDING.lock().unwrap();
        let policy = Policy::enabled();
        seismograph::recorder(
            Configuration::new()
                .general_events(policy)
                .event_capacity_per_thread(EventBufferCapacity::new(1024)),
        );
        seismograph::recorder::clear_buffers().unwrap();
        Self { _lock: lock }
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

fn current_events() -> Vec<Event> {
    seismograph::recorder::current_thread_events().unwrap()
}

fn assert_event_line(events: &[Event], kind: EventKind, expected_line: u32) {
    let matching: Vec<_> = events.iter().filter(|event| event.kind == kind).collect();
    assert!(
        !matching.is_empty(),
        "expected at least one {kind:?} event at line {expected_line}, got none"
    );
    for event in matching {
        let location = event.location.as_ref().unwrap();
        assert_eq!(
            (location.file(), location.line()),
            (file!(), expected_line),
            "event {kind:?} recorded wrong location {location}"
        );
    }
}

#[test]
fn queue_streams_and_sinks_record_the_locations_of_their_calls() {
    let _recording = RecordingGuard::start();

    let (mut sender, mut receiver) = bounded::<u32>(1);
    let mut context = Context::from_waker(Waker::noop());
    let before = current_events().len();
    let next_pending_line = line!() + 1;
    assert!(Pin::new(&mut receiver).poll_next(&mut context).is_pending());
    assert!(Pin::new(&mut sender).poll_ready(&mut context).is_ready());
    let start_line = line!() + 1;
    Pin::new(&mut sender).start_send(5).unwrap();
    let mut unreserved = sender.clone();
    let rejected_line = line!() + 1;
    assert!(Pin::new(&mut unreserved).start_send(6).unwrap_err().is_full());
    let next_ready_line = line!() + 1;
    assert_eq!(Pin::new(&mut receiver).poll_next(&mut context), Poll::Ready(Some(5)));

    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::ChannelReceiveContention, next_pending_line);
    assert_event_line(slice, EventKind::ChannelSend, start_line);
    assert_event_line(slice, EventKind::ChannelSendContention, rejected_line);
    assert_event_line(slice, EventKind::ChannelReceive, next_ready_line);
}
