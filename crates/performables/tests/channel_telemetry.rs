// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for channel runtime telemetry.

use performables::sync::channel::{bounded, unbounded, watch};
use seismograph::recorder::Configuration;
use seismograph::recorder::event::EventKind;
#[test]
fn channel_operations_share_runtime_telemetry_identity() {
    let thread_id = seismograph::recorder::thread_id();
    seismograph::recorder(
        Configuration::default()
            .general_events(seismograph::recorder::Policy::enabled().capture_backtraces(true))
            .event_capacity_per_thread(if cfg!(miri) {
                seismograph::recorder::EventBufferCapacity::new(64)
            } else {
                seismograph::recorder::EventBufferCapacity::default()
            }),
    );
    let _ = seismograph::snapshot(
        seismograph::snapshot::SnapshotOptions::default().event_buffers(seismograph::snapshot::EventBufferDisposition::Release),
    );

    // Keep the watch allocation live so recycled addresses cannot satisfy its telemetry assertions.
    let (watch_sender, watch_receiver) = watch(1);
    let (bounded_sender, bounded_receiver) = bounded(1);
    bounded_sender.try_send(1).unwrap();
    assert!(bounded_sender.try_send(2).is_err());
    assert_eq!(bounded_receiver.try_recv(), Ok(1));

    let (sender, receiver) = unbounded();
    sender.try_send(1).unwrap();
    sender.try_send(2).unwrap();
    sender.try_send(3).unwrap();
    assert_eq!(receiver.try_recv(), Ok(1));
    sender.try_send(4).unwrap();
    drop((bounded_sender, bounded_receiver, sender, receiver));

    watch_sender.send(2).unwrap();
    drop(watch_receiver);

    let encoded = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
    let snapshot = seismograph::snapshot::decode(encoded.as_bytes()).unwrap().events;
    let watch_id = snapshot
        .events
        .iter()
        .rev()
        .find(|event| event.thread_id == thread_id && event.kind == EventKind::ChannelSend)
        .and_then(seismograph::recorder::event::Event::object_id)
        .unwrap();
    assert_eq!(
        snapshot
            .events
            .iter()
            .filter(|event| event.thread_id == thread_id)
            .filter(|event| event.object_id() == Some(watch_id) && event.kind == EventKind::ChannelClose)
            .count(),
        1
    );
    let channel_ids = snapshot
        .events
        .iter()
        .filter(|event| event.thread_id == thread_id)
        .filter(|event| event.kind == EventKind::ChannelSend)
        .filter_map(seismograph::recorder::event::Event::object_id)
        .collect::<std::collections::HashSet<_>>();
    assert!(channel_ids.iter().any(|object_id| {
        snapshot
            .events
            .iter()
            .filter(|event| event.thread_id == thread_id)
            .filter(|event| event.object_id() == Some(*object_id))
            .any(|event| event.kind == EventKind::ChannelReceive)
            && snapshot
                .events
                .iter()
                .filter(|event| event.thread_id == thread_id)
                .filter(|event| event.object_id() == Some(*object_id))
                .any(|event| event.kind == EventKind::ChannelSendContention)
            && snapshot
                .events
                .iter()
                .filter(|event| event.thread_id == thread_id)
                .filter(|event| event.object_id() == Some(*object_id))
                .any(|event| event.kind == EventKind::ChannelClose)
    }));
    let watermark_object = snapshot
        .events
        .iter()
        .find(|event| event.thread_id == thread_id && event.kind == EventKind::ChannelHighWatermark && event.measurement() == Some(3))
        .unwrap()
        .object_id()
        .unwrap();
    assert_eq!(
        snapshot
            .events
            .iter()
            .filter(|event| event.thread_id == thread_id)
            .filter(|event| event.object_id() == Some(watermark_object) && event.kind == EventKind::ChannelHighWatermark)
            .filter_map(seismograph::recorder::event::Event::measurement)
            .collect::<Vec<_>>(),
        vec![1, 2, 3],
    );

    seismograph::recorder(Configuration::default());
    drop(watch_sender);
}
