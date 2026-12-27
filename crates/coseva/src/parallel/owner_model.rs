// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native atomics outside explicit weak-memory ownership models.

use core::sync::atomic::{self, Ordering};
use std::cell::Cell;
use std::sync::Arc;

use super::ChunkOwners;

std::thread_local! {
    static MODELED: Cell<bool> = const { Cell::new(false) };
}

fn in_model<T>(run: impl FnOnce() -> T) -> T {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            MODELED.set(self.0);
        }
    }
    let _reset = Reset(MODELED.replace(true));
    run()
}

pub(super) fn fence(order: Ordering) {
    if MODELED.get() {
        loom::sync::atomic::fence(order);
    } else {
        atomic::fence(order);
    }
}

macro_rules! modeled_atomic {
    ($name:ident, $value:ty) => {
        pub(super) enum $name {
            Native(atomic::$name),
            Modeled(loom::sync::atomic::$name),
        }

        impl $name {
            pub(super) fn new(value: $value) -> Self {
                if MODELED.get() {
                    Self::Modeled(loom::sync::atomic::$name::new(value))
                } else {
                    Self::Native(atomic::$name::new(value))
                }
            }

            pub(super) fn load(&self, order: Ordering) -> $value {
                match self {
                    Self::Native(value) => value.load(order),
                    Self::Modeled(value) => value.load(order),
                }
            }

            pub(super) fn store(&self, value: $value, order: Ordering) {
                match self {
                    Self::Native(atom) => atom.store(value, order),
                    Self::Modeled(atom) => atom.store(value, order),
                }
            }
        }
    };
}

modeled_atomic!(AtomicUsize, usize);
modeled_atomic!(AtomicBool, bool);

/// Verify the `ChunkOwners` observe-or-notify wake-up protocol under Loom.
///
/// Rather than parking the waiter on a condition variable inside Loom, the
/// waiter runs `register_waiter` (publishing `waiting_chunk` and the `SeqCst`
/// fence) and then checks whether the slot assignment or closure is already
/// visible. The publisher calls `assign` or `close_all`, which bumps
/// `wait_locks` whenever it takes the `waiting` lock notification path in
/// `ChunkOwners::wake`. If the waiter misses the publication, the publisher
/// must have taken that notification path; otherwise a parked waiter could miss
/// its wake-up. The native parked-waiter `Mutex`/`Condvar` loop is exercised by
/// `mutation_tests::owner_assignment_and_close_wake_a_registered_waiter_without_hanging_the_test`.
fn model_owner_wakeup(close: bool) {
    let mut model = loom::model::Builder::new();
    // Bounded preemption exploration; keeps the two-thread state space small
    // while covering the store-load interleavings around the `SeqCst` fences.
    model.preemption_bound = Some(2);
    model.check(move || {
        in_model(|| {
            let owners = Arc::new(ChunkOwners::new(2, 1));
            let waiter = {
                let owners = Arc::clone(&owners);
                loom::thread::spawn(move || {
                    in_model(|| {
                        owners.register_waiter(1);
                        owners.slots[1].load(Ordering::Acquire) != super::UNASSIGNED_OWNER || owners.closed.load(Ordering::Acquire)
                    })
                })
            };
            let publisher = {
                let owners = Arc::clone(&owners);
                loom::thread::spawn(move || {
                    in_model(|| {
                        if close {
                            owners.close_all();
                        } else {
                            owners.assign(1, 7);
                        }
                    });
                })
            };
            let observed = waiter.join().unwrap();
            publisher.join().unwrap();
            assert!(
                observed || owners.wait_locks.load(Ordering::Relaxed) != 0,
                "owner publication must be observed or wake the registered waiter"
            );
        });
    });
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn owner_assignment_cannot_miss_concurrent_registration() {
    model_owner_wakeup(false);
}

#[test]
#[cfg_attr(miri, ignore = "Loom needs native context switches; native and careful suites explore this model")]
fn owner_closure_cannot_miss_concurrent_registration() {
    model_owner_wakeup(true);
}
