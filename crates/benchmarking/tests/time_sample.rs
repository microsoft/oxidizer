// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for sampling public benchmark helpers.

use std::cell::RefCell;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use benchmarking::{time_sample, time_sample_async, time_sample_with_inputs};

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());

    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[test]
fn time_sample_runs_all_iterations() {
    let mut calls = 0_u64;
    _ = time_sample(11, || {
        calls += 1;
    });

    assert_eq!(calls, 11);
}

#[test]
fn time_sample_async_receives_each_iteration_index() {
    let events = Rc::new(RefCell::new(Vec::new()));
    _ = block_on(time_sample_async(4, |iteration| {
        events.borrow_mut().push(("started", iteration));
        let events = Rc::clone(&events);
        async move {
            events.borrow_mut().push(("completed", iteration));
        }
    }));

    assert_eq!(
        *events.borrow(),
        [
            ("started", 0),
            ("completed", 0),
            ("started", 1),
            ("completed", 1),
            ("started", 2),
            ("completed", 2),
            ("started", 3),
            ("completed", 3),
        ]
    );
}

struct DropRecorder {
    event: &'static str,
    events: Rc<RefCell<Vec<&'static str>>>,
}

impl Drop for DropRecorder {
    fn drop(&mut self) {
        self.events.borrow_mut().push(self.event);
    }
}

#[test]
fn time_sample_with_inputs_ends_measurement_before_teardown() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let input = DropRecorder {
        event: "input dropped",
        events: Rc::clone(&events),
    };

    _ = time_sample_with_inputs(
        vec![input],
        |iterations| {
            assert_eq!(iterations, 1);
            events.borrow_mut().push("measurement started");
            DropRecorder {
                event: "measurement ended",
                events: Rc::clone(&events),
            }
        },
        |_| {
            events.borrow_mut().push("benchmark invoked");
            DropRecorder {
                event: "output dropped",
                events: Rc::clone(&events),
            }
        },
    );

    // The contract requires measurement to end before either input or output teardown,
    // without specifying their relative drop order.
    let recorded = events.borrow();
    assert!(
        matches!(
            recorded.as_slice(),
            [
                "measurement started",
                "benchmark invoked",
                "measurement ended",
                "output dropped",
                "input dropped",
            ] | [
                "measurement started",
                "benchmark invoked",
                "measurement ended",
                "input dropped",
                "output dropped",
            ]
        ),
        "unexpected lifecycle event sequence: {recorded:?}"
    );
}

#[test]
fn empty_samples_do_not_start_measurement() {
    let mut measured = false;
    let mut invoked = false;

    let elapsed = time_sample_with_inputs(
        Vec::<u8>::new(),
        |_| {
            measured = true;
        },
        |_| {
            invoked = true;
        },
    );

    assert_eq!(elapsed, Duration::ZERO);
    assert!(!measured);
    assert!(!invoked);
}

#[test]
fn time_sample_with_inputs_processes_all_inputs() {
    let mut seen = Vec::new();
    _ = time_sample_with_inputs(
        vec![1_u8, 2, 3, 4],
        |_| (),
        |input| {
            seen.push(*input);
            *input += 1;
        },
    );

    assert_eq!(seen, vec![1, 2, 3, 4]);
}

#[test]
fn zero_iteration_samples_do_not_invoke_callbacks() {
    let mut sync_invoked = false;
    let mut async_invoked = false;

    assert_eq!(
        time_sample(0, || {
            sync_invoked = true;
        }),
        Duration::ZERO
    );
    assert_eq!(
        block_on(time_sample_async(0, |_| {
            async_invoked = true;
            std::future::ready(())
        })),
        Duration::ZERO
    );

    assert!(!sync_invoked);
    assert!(!async_invoked);
}
