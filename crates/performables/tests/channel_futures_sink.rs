// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Futures sink behavior for executor-independent channels.

use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};

use futures_sink::Sink;
use performables::sync::channel::bounded;
use performables_testing::edge_cases::Task;
use performables_testing::waker::panic_on_drop_waker;

#[test]
fn dropping_the_final_receiver_wakes_senders_before_its_waker_panics() {
    let (mut reserving_sender, mut receiver) = bounded::<u32>(1);
    let sender = reserving_sender.clone();
    let mut context = Context::from_waker(Waker::noop());
    assert!(Pin::new(&mut reserving_sender).poll_ready(&mut context).is_ready());

    let receive_waker = panic_on_drop_waker();
    assert!(receiver.poll_recv(&mut Context::from_waker(&receive_waker)).is_pending());
    // The receive registration now owns the final waker handle, so receiver
    // teardown releases it and triggers the panic below.
    drop(receive_waker);

    let send_task = Task::new();
    let mut send = pin!(sender.send_async(7));
    assert!(send_task.poll(send.as_mut()).is_pending());

    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receiver))).is_err());
    assert_eq!(send_task.wakes(), 1);
    assert!(matches!(send_task.poll(send.as_mut()), Poll::Ready(Err(error)) if error.is_closed()));
}
