// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Futures sink behavior for executor-independent channels.

#![expect(clippy::manual_noop_waker, reason = "the custom waker must panic on its final drop")]
#![expect(clippy::panic, reason = "the test requires a controlled waker drop panic")]

use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use futures_sink::Sink;
use performables::sync::channel::bounded;

#[derive(Default)]
struct WakeCounter(AtomicUsize);

impl Wake for WakeCounter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

struct PanicOnDrop;

impl Wake for PanicOnDrop {
    fn wake(self: Arc<Self>) {}
}

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("the waker panicked on drop");
    }
}

#[test]
fn dropping_the_final_receiver_wakes_senders_before_its_waker_panics() {
    let (mut reserving_sender, mut receiver) = bounded::<u32>(1);
    let sender = reserving_sender.clone();
    let mut context = Context::from_waker(Waker::noop());
    assert!(Pin::new(&mut reserving_sender).poll_ready(&mut context).is_ready());

    let receive_waker = Waker::from(Arc::new(PanicOnDrop));
    assert!(receiver.poll_recv(&mut Context::from_waker(&receive_waker)).is_pending());
    drop(receive_waker);

    let counter = Arc::new(WakeCounter::default());
    let send_waker = Waker::from(Arc::clone(&counter));
    let mut send = pin!(sender.send_async(7));
    assert!(send.as_mut().poll(&mut Context::from_waker(&send_waker)).is_pending());

    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receiver))).is_err());
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    assert!(matches!(send.as_mut().poll(&mut Context::from_waker(&send_waker)), Poll::Ready(Err(error)) if error.is_closed()));
}
