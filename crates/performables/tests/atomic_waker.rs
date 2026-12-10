// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Registration, replacement and wake delivery of `AtomicWaker`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Wake, Waker};
use std::thread::{park_timeout, spawn};
use std::time::{Duration, Instant};

use performables::sync::waker::AtomicWaker;
use support::{DEADLINE, Task, join};
use testing_aids::is_mutation_testing;

#[path = "support/edge_cases.rs"]
mod support;
#[path = "support/waker.rs"]
mod waker_support;

#[test]
fn a_registered_waker_is_woken_once_and_removed() {
    let slot = AtomicWaker::new();
    let task = Task::new();
    slot.wake();
    assert!(
        task.poll(std::pin::pin!(std::future::poll_fn(|cx| {
            slot.register(cx.waker());
            Poll::<()>::Pending
        })))
        .is_pending()
    );
    assert_eq!(task.references(), 3);
    slot.wake();
    assert_eq!((task.wakes(), task.references()), (1, 2));
    slot.wake();
    assert_eq!(task.wakes(), 1);
}

#[test]
fn registering_the_same_waker_keeps_it_and_a_new_waker_replaces_it() {
    let slot = AtomicWaker::default();
    let first = Task::new();
    let second = Task::new();
    let register = |task: &Task| {
        assert!(
            task.poll(std::pin::pin!(std::future::poll_fn(|cx| {
                slot.register(cx.waker());
                Poll::<()>::Pending
            })))
            .is_pending()
        );
    };
    register(&first);
    register(&first);
    assert_eq!(first.references(), 3);
    register(&second);
    assert_eq!((first.references(), second.references()), (2, 3));
    slot.wake();
    assert_eq!((first.wakes(), second.wakes()), (0, 1));
}

#[test]
fn take_returns_the_waker_without_waking_it() {
    let slot = AtomicWaker::new();
    let wakes = Arc::new(Count::default());
    slot.register(&Waker::from(Arc::clone(&wakes)));
    assert_eq!(format!("{slot:?}"), "AtomicWaker { registered: true, .. }");
    let taken = slot.take().unwrap();
    assert_eq!(format!("{slot:?}"), "AtomicWaker { registered: false, .. }");
    assert!(slot.take().is_none());
    assert_eq!(wakes.0.load(Ordering::Relaxed), 0);
    taken.wake();
    assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
}

#[test]
fn a_waker_may_wake_the_slot_from_its_clone() {
    let slot = Arc::new(AtomicWaker::new());
    let reentrant = Arc::clone(&slot);
    let waker = waker_support::clone_hook_waker(move || reentrant.wake());
    slot.register(&waker);
    assert!(slot.take().is_some());
}

#[test]
fn a_waker_may_register_again_from_its_drop() {
    struct Reregister(Arc<AtomicWaker>, Mutex<Option<Waker>>);
    impl Wake for Reregister {
        fn wake(self: Arc<Self>) {
            unreachable!("the test replaces this waker before anything wakes it");
        }
    }
    impl Drop for Reregister {
        fn drop(&mut self) {
            if let Some(waker) = self.1.get_mut().unwrap().take() {
                self.0.register(&waker);
            }
        }
    }

    let slot = Arc::new(AtomicWaker::new());
    let task = Task::new();
    let replacement = Waker::from(Arc::new(Count::default()));
    slot.register(&Waker::from(Arc::new(Reregister(Arc::clone(&slot), Mutex::new(Some(replacement))))));
    assert!(
        task.poll(std::pin::pin!(std::future::poll_fn(|cx| {
            slot.register(cx.waker());
            Poll::<()>::Pending
        })))
        .is_pending()
    );
    // The replaced waker's destructor registered its own waker after this task's.
    assert_eq!(task.references(), 2);
    assert!(slot.take().is_some());
}

#[test]
fn a_wake_from_another_thread_completes_a_registered_wait() {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let rounds = if cfg!(miri) { 2 } else { 100 };
    for _ in 0..rounds {
        let slot = Arc::new(AtomicWaker::new());
        let ready = Arc::new(AtomicBool::new(false));
        let producer = spawn({
            let slot = Arc::clone(&slot);
            let ready = Arc::clone(&ready);
            move || {
                ready.store(true, Ordering::Release);
                slot.wake();
            }
        });
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let deadline = Instant::now() + DEADLINE;
        loop {
            slot.register(&waker);
            if ready.load(Ordering::Acquire) {
                break;
            }
            if is_mutation_testing() {
                std::thread::park();
            } else {
                park_timeout(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
                assert!(Instant::now() < deadline, "a registered wait must observe the wake");
            }
        }
        join(producer);
    }
}

#[test]
fn atomic_wakers_are_thread_safe() {
    static SLOT: AtomicWaker = AtomicWaker::new();
    fn send_sync<T: Send + Sync>() {}
    send_sync::<AtomicWaker>();
    SLOT.wake();
}

#[derive(Default)]
struct Count(AtomicUsize);

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
