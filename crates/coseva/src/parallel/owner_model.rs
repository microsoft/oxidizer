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

fn model_owner_wakeup(close: bool) {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(2);
    model.check(move || {
        in_model(|| {
            let owners = Arc::new(ChunkOwners::new(2, 1));
            let waiting = Arc::clone(&owners);
            let waiter = loom::thread::spawn(move || {
                in_model(|| {
                    waiting.register_waiter(1);
                    waiting.slots[1].load(Ordering::Acquire) != super::UNASSIGNED_OWNER || waiting.closed.load(Ordering::Acquire)
                })
            });
            let publishing = Arc::clone(&owners);
            let publisher = loom::thread::spawn(move || {
                in_model(|| {
                    if close {
                        publishing.close_all();
                    } else {
                        publishing.assign(1, 7);
                    }
                });
            });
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
