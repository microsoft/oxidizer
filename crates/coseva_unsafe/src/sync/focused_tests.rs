// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::*;

#[test]
fn nonblocking_channel_enforces_requested_capacity_and_wraps_in_fifo_order() {
    for capacity in [0, 1, 2, 3, 5, 7, 8, 9] {
        let limit = capacity.max(1);
        let (sender, receiver) = spsc_channel(capacity);
        assert_eq!(receiver.try_recv(), Err(SpscTryRecvError::Empty));
        for round in 0..20 {
            for index in 0..limit {
                assert_eq!(sender.try_send(round * limit + index), Ok(()));
            }
            assert_eq!(sender.try_send(usize::MAX), Err(SpscTrySendError::Full(usize::MAX)));
            for index in 0..limit {
                assert_eq!(receiver.try_recv(), Ok(round * limit + index));
            }
            assert_eq!(receiver.try_recv(), Err(SpscTryRecvError::Empty));
        }
        assert_eq!(sender.send(42), Ok(()));
        drop(sender);
        assert_eq!(receiver.try_recv(), Ok(42));
        assert_eq!(receiver.try_recv(), Err(SpscTryRecvError::Disconnected));
        assert_eq!(receiver.recv(), Err(SpscRecvError));
    }
}

#[test]
fn sends_after_receiver_disconnect_return_ownership_even_when_the_ring_was_full() {
    for full in [false, true] {
        let (sender, receiver) = spsc_channel(1);
        if full {
            assert_eq!(sender.try_send(1), Ok(()));
        }
        drop(receiver);
        assert_eq!(sender.try_send(2), Err(SpscTrySendError::Disconnected(2)));
        assert_eq!(sender.send(3), Err(3));
    }
}

#[derive(Debug)]
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn partially_consumed_wrapped_queues_drop_each_remaining_value_once() {
    for sender_first in [false, true] {
        let drops = Arc::new(AtomicUsize::new(0));
        let (sender, receiver) = spsc_channel(3);
        for _ in 0..3 {
            sender.try_send(Counted(Arc::clone(&drops))).expect("space");
        }
        drop(receiver.try_recv().expect("first value"));
        drop(receiver.try_recv().expect("second value"));
        for _ in 0..2 {
            sender.try_send(Counted(Arc::clone(&drops))).expect("wrapped space");
        }
        assert_eq!(drops.load(Ordering::Relaxed), 2);
        if sender_first {
            drop(sender);
            assert_eq!(drops.load(Ordering::Relaxed), 2);
            drop(receiver);
        } else {
            drop(receiver);
            assert_eq!(drops.load(Ordering::Relaxed), 2);
            drop(sender);
        }
        assert_eq!(drops.load(Ordering::Relaxed), 5);
    }
}

#[test]
fn disjoint_builder_moves_owned_values_in_chunk_order_including_empty_chunks() {
    let builder = DisjointVecBuilder::from_chunk_lens(&[0, 2, 0, 1, 0]);
    builder.write_chunk(3, vec![String::from("third")]);
    builder.write_chunk(4, vec![]);
    builder.write_chunk(0, vec![]);
    builder.write_chunk(1, vec![String::from("first"), String::from("second")]);
    builder.write_chunk(2, vec![]);
    assert_eq!(builder.into_vec(), ["first", "second", "third"]);
    assert_eq!(DisjointVecBuilder::<usize>::from_chunk_lens(&[]).into_vec(), []);
}

#[test]
fn disjoint_builder_rejections_drop_rejected_and_committed_values_exactly_once() {
    let drops = Arc::new(AtomicUsize::new(0));
    let builder = DisjointVecBuilder::from_chunk_lens(&[1, 2, 0]);
    builder.write_chunk(0, vec![Counted(Arc::clone(&drops))]);
    let duplicate = panic::catch_unwind(AssertUnwindSafe(|| {
        builder.write_chunk(0, vec![Counted(Arc::clone(&drops))]);
    }));
    duplicate.expect_err("duplicate chunk");
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    let mismatch = panic::catch_unwind(AssertUnwindSafe(|| {
        builder.write_chunk(1, vec![Counted(Arc::clone(&drops))]);
    }));
    mismatch.expect_err("wrong chunk length");
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    for out_of_bounds in [3, usize::MAX] {
        let oob = panic::catch_unwind(AssertUnwindSafe(|| {
            builder.write_chunk(out_of_bounds, vec![Counted(Arc::clone(&drops))]);
        }));
        oob.expect_err("chunk index out of bounds");
    }
    assert_eq!(drops.load(Ordering::Relaxed), 4);
    drop(builder);
    assert_eq!(drops.load(Ordering::Relaxed), 5);
}

#[test]
#[should_panic(expected = "disjoint vec total length overflowed usize")]
fn disjoint_builder_rejects_overflowing_total_len() {
    _ = DisjointVecBuilder::<u8>::from_chunk_lens(&[usize::MAX, 1]);
}

#[test]
fn native_unwinds_drop_unread_channel_items_and_partial_builders_once() {
    let channel_drops = Arc::new(AtomicUsize::new(0));
    let channel_unwind = panic::catch_unwind(AssertUnwindSafe(|| {
        let (sender, receiver) = spsc_channel(3);
        sender.try_send(Counted(Arc::clone(&channel_drops))).expect("space");
        sender.try_send(Counted(Arc::clone(&channel_drops))).expect("space");
        drop(receiver.try_recv().expect("first value"));
        sender.try_send(Counted(Arc::clone(&channel_drops))).expect("wrapped space");
        panic!("unwind channel state");
    }));
    channel_unwind.expect_err("channel unwind");
    assert_eq!(channel_drops.load(Ordering::Relaxed), 3);

    let builder_drops = Arc::new(AtomicUsize::new(0));
    let builder_unwind = panic::catch_unwind(AssertUnwindSafe(|| {
        let builder = DisjointVecBuilder::from_chunk_lens(&[0, 2, 1]);
        builder.write_chunk(0, vec![]);
        builder.write_chunk(1, vec![Counted(Arc::clone(&builder_drops)), Counted(Arc::clone(&builder_drops))]);
        panic!("unwind partial builder");
    }));
    builder_unwind.expect_err("builder unwind");
    assert_eq!(builder_drops.load(Ordering::Relaxed), 2);
}

#[test]
fn debug_channel_halves_iterator_and_builder_do_not_require_debug_items() {
    struct Opaque;
    let (sender, receiver) = spsc_channel::<Opaque>(3);
    _ = alloc::format!("{sender:?}");
    _ = alloc::format!("{receiver:?}");
    _ = alloc::format!("{:?}", receiver.into_iter());
    let builder = DisjointVecBuilder::<Opaque>::from_chunk_lens(&[2, 0, 3]);
    _ = alloc::format!("{builder:?}");
}

fn observe_registration(state: &SpscState<usize>) -> mpsc::Receiver<u8> {
    let (observer, registration) = mpsc::channel();
    state.wait_observer.set(observer).unwrap();
    registration
}

fn wait_for_flag(state: &SpscState<usize>, registration: &mpsc::Receiver<u8>, flag: u8) {
    assert_eq!(registration.recv_timeout(Duration::from_secs(30)).unwrap(), flag);
    // Registration holds this lock until the worker enters the condition wait.
    let _guard = state.wait_lock.lock().unwrap();
    assert_eq!(state.waiters.load(Ordering::Relaxed) & flag, flag);
    assert_ne!(state.waits.load(Ordering::Relaxed), 0);
}

#[test]
fn sleeping_sender_wakes_for_space_or_disconnect_and_clears_its_waiter_bit() {
    for disconnect in [false, true] {
        let (sender, receiver) = spsc_channel(1);
        assert_eq!(sender.try_send(11), Ok(()));
        let state = Arc::clone(&sender.state);
        let registration = observe_registration(&state);
        let (finished, completion) = mpsc::channel();
        let worker = thread::spawn(move || {
            finished.send(sender.send(23)).expect("completion observer");
        });
        wait_for_flag(&state, &registration, SEND_WAITING);
        let registered = state.waiters.load(Ordering::Relaxed);
        let was_blocked = completion.try_recv().is_err();
        if disconnect {
            drop(receiver);
        } else {
            assert_eq!(receiver.try_recv(), Ok(11));
        }
        let result = completion.recv_timeout(Duration::from_secs(30));
        if result.is_err() {
            state.closed.fetch_or(RECEIVER_CLOSED, Ordering::Release);
            state.wake();
        }
        worker.join().expect("sender thread");
        assert_eq!(registered, SEND_WAITING);
        assert!(was_blocked, "a full ring must not accept another item");
        assert_eq!(result.expect("send must be woken"), if disconnect { Err(23) } else { Ok(()) });
        assert!(
            state.wake_locks.load(Ordering::Relaxed) >= 1,
            "publisher must wake registered sender"
        );
        assert_eq!(state.waiters.load(Ordering::Relaxed) & SEND_WAITING, 0);
    }
}

#[test]
fn sleeping_receiver_wakes_for_data_or_disconnect_and_clears_its_waiter_bit() {
    for disconnect in [false, true] {
        let (sender, receiver) = spsc_channel::<usize>(1);
        let state = Arc::clone(&receiver.state);
        let registration = observe_registration(&state);
        let (finished, completion) = mpsc::channel();
        let worker = thread::spawn(move || {
            finished.send(receiver.recv()).expect("completion observer");
        });
        wait_for_flag(&state, &registration, RECV_WAITING);
        let registered = state.waiters.load(Ordering::Relaxed);
        let was_blocked = completion.try_recv().is_err();
        if disconnect {
            drop(sender);
        } else {
            assert_eq!(sender.try_send(41), Ok(()));
        }
        let result = completion.recv_timeout(Duration::from_secs(30));
        if result.is_err() {
            state.closed.fetch_or(SENDER_CLOSED, Ordering::Release);
            state.wake();
        }
        worker.join().expect("receiver thread");
        assert_eq!(registered, RECV_WAITING);
        assert!(was_blocked, "an empty connected queue must block");
        assert_eq!(
            result.expect("receive must be woken"),
            if disconnect { Err(SpscRecvError) } else { Ok(41) }
        );
        assert!(
            state.wake_locks.load(Ordering::Relaxed) >= 1,
            "publisher must wake registered receiver"
        );
        assert_eq!(state.waiters.load(Ordering::Relaxed) & RECV_WAITING, 0);
    }
}

#[test]
fn channel_counter_wraparound_preserves_ring_indices_and_requested_capacity() {
    let (sender, receiver) = spsc_channel(3);
    let state = &sender.state;
    assert_eq!(state.buf.len(), 4);
    assert_eq!(state.waiters.load(Ordering::Relaxed), 0);
    state.head.0.store(usize::MAX - 1, Ordering::Relaxed);
    state.tail.0.store(usize::MAX - 1, Ordering::Relaxed);
    for value in [7, 11, 19] {
        assert_eq!(sender.try_send(value), Ok(()));
    }
    assert_eq!(sender.try_send(29), Err(SpscTrySendError::Full(29)));
    assert_eq!(state.tail.0.load(Ordering::Relaxed), 1);
    for value in [7, 11, 19] {
        assert_eq!(receiver.try_recv(), Ok(value));
    }
    assert_eq!(state.head.0.load(Ordering::Relaxed), 1);
    assert_eq!(receiver.try_recv(), Err(SpscTryRecvError::Empty));
}

#[test]
fn uncontended_channel_operations_never_acquire_the_wakeup_mutex() {
    let (sender, receiver) = spsc_channel(2);
    let state = Arc::clone(&sender.state);
    for value in [7, 11, 19] {
        assert_eq!(sender.try_send(value), Ok(()));
        assert_eq!(receiver.try_recv(), Ok(value));
    }
    assert_eq!(state.wake_locks.load(Ordering::Relaxed), 0);
    drop(sender);
    assert_eq!(state.closed.load(Ordering::Relaxed), SENDER_CLOSED);
    assert_eq!(state.wake_locks.load(Ordering::Relaxed), 0);
    drop(receiver);
    assert_eq!(state.closed.load(Ordering::Relaxed), SENDER_CLOSED | RECEIVER_CLOSED);
    assert_eq!(state.wake_locks.load(Ordering::Relaxed), 0);

    let (sender, receiver) = spsc_channel::<usize>(1);
    let state = Arc::clone(&sender.state);
    drop(receiver);
    assert_eq!(state.closed.load(Ordering::Relaxed), RECEIVER_CLOSED);
    assert_eq!(state.wake_locks.load(Ordering::Relaxed), 0);
    drop(sender);
    assert_eq!(state.wake_locks.load(Ordering::Relaxed), 0);
}

#[test]
fn closed_channel_rechecks_a_send_published_after_the_first_empty_observation() {
    let (sender, receiver) = spsc_channel(3);
    for value in [3, 5, 7, 11, 13] {
        sender.try_send(value).unwrap();
        assert_eq!(receiver.try_recv(), Ok(value));
    }
    assert_eq!(receiver.state.head.0.load(Ordering::Relaxed), 5);
    assert_eq!(
        receiver.try_recv_after_empty(|| {
            sender.try_send(41).unwrap();
            sender.try_send(43).unwrap();
            drop(sender);
        }),
        Ok(41)
    );
    assert_eq!(receiver.state.head.0.load(Ordering::Relaxed), 6);
    assert_eq!(receiver.try_recv(), Ok(43));
    assert_eq!(receiver.try_recv(), Err(SpscTryRecvError::Disconnected));
}

fn model_wakeup(action: usize) {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(2);
    model.check(move || {
        model_atomics::in_model(|| {
            let (sender, receiver) = spsc_channel(1);
            let state = Arc::clone(&sender.state);
            if action == 2 {
                sender.try_send(41).unwrap();
            }
            let waiter = {
                let state = Arc::clone(&state);
                loom::thread::spawn(move || {
                    // Every model participant must enter `in_model` so `fence`
                    // dispatches through Loom on this thread too.
                    model_atomics::in_model(|| {
                        // Exercise the production registration/recheck sequence
                        // without parking so the real wake mutex stays free.
                        if action < 2 {
                            state.register_waiter(RECV_WAITING);
                            state.recv_wait_ready()
                        } else {
                            state.register_waiter(SEND_WAITING);
                            !matches!(state.send_wait_state(), SendWaitState::Full)
                        }
                    })
                })
            };
            let publisher = match action {
                0 => loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        sender.try_send(41).unwrap();
                        (Some(sender), None)
                    })
                }),
                1 => loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        drop(sender);
                        (None, None)
                    })
                }),
                2 => loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        assert_eq!(receiver.try_recv(), Ok(41));
                        (None, Some(receiver))
                    })
                }),
                _ => loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        drop(receiver);
                        (None, None)
                    })
                }),
            };
            let observed_publication = waiter.join().unwrap();
            let _published_half = publisher.join().unwrap();
            assert!(
                observed_publication || state.wake_locks.load(Ordering::Relaxed) != 0,
                "a registered waiter must observe publication or receive a wakeup"
            );
        });
    });
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn sending_cannot_miss_a_concurrent_receiver_registration() {
    model_wakeup(0);
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn closing_sender_cannot_miss_a_concurrent_receiver_registration() {
    model_wakeup(1);
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn receiving_cannot_miss_a_concurrent_sender_registration() {
    model_wakeup(2);
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn closing_receiver_cannot_miss_a_concurrent_sender_registration() {
    model_wakeup(3);
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn disjoint_builder_relaxed_reservation_synchronizes_parallel_writes() {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        model_atomics::in_model(|| {
            let builder = Arc::new(DisjointVecBuilder::<usize>::from_chunk_lens(&[2, 0, 2]));
            let first = {
                let builder = Arc::clone(&builder);
                loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        builder.write_chunk(0, vec![10, 20]);
                    });
                })
            };
            let second = {
                let builder = Arc::clone(&builder);
                loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        builder.write_chunk(1, vec![]);
                        builder.write_chunk(2, vec![30, 40]);
                    });
                })
            };
            first.join().unwrap();
            second.join().unwrap();
            let out = Arc::try_unwrap(builder).ok().unwrap().into_vec();
            assert_eq!(out, [10, 20, 30, 40]);
        });
    });
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn disjoint_builder_relaxed_reservation_allows_only_one_contending_writer() {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        model_atomics::in_model(|| {
            let builder = Arc::new(DisjointVecBuilder::<usize>::from_chunk_lens(&[1]));
            let first = {
                let builder = Arc::clone(&builder);
                loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        panic::catch_unwind(AssertUnwindSafe(|| {
                            builder.write_chunk(0, vec![1]);
                        }))
                        .is_ok()
                    })
                })
            };
            let second = {
                let builder = Arc::clone(&builder);
                loom::thread::spawn(move || {
                    model_atomics::in_model(|| {
                        panic::catch_unwind(AssertUnwindSafe(|| {
                            builder.write_chunk(0, vec![2]);
                        }))
                        .is_ok()
                    })
                })
            };
            let first_won = first.join().unwrap();
            let second_won = second.join().unwrap();
            assert_ne!(first_won, second_won, "exactly one writer must claim the chunk");
            let expected = if first_won { 1 } else { 2 };
            let out = Arc::try_unwrap(builder).ok().unwrap().into_vec();
            assert_eq!(out, [expected]);
        });
    });
}

#[test]
fn spsc_channel_rejects_capacity_exceeding_max_power_of_two() {
    let max_ring = 1_usize << (usize::BITS - 1);
    let result = panic::catch_unwind(|| {
        let _ = spsc_channel::<u8>(max_ring + 1);
    });
    assert!(result.is_err());
}
