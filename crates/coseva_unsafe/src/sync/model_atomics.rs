// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Select modeled atomics only inside explicit Loom executions.

use core::sync::atomic::{self, Ordering};
use std::cell::Cell;

std::thread_local! {
    static MODELED: Cell<bool> = const { Cell::new(false) };
}

/// Runs `run` with Loom-modeled atomics and fences enabled on the current thread.
///
/// Ordinary native unit tests leave `MODELED` false so they run against native
/// atomics. Every participant thread in a Loom model must enter `in_model` for
/// its own operations, even when accessing modeled atomic instances created in
/// another thread: each atomic remembers its backend from construction, whereas
/// [`fence`] reads the calling thread's `MODELED` flag on every call.
pub(super) fn in_model<T>(run: impl FnOnce() -> T) -> T {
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
        #[derive(Debug)]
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
modeled_atomic!(AtomicU8, u8);

impl AtomicUsize {
    pub(super) fn fetch_add(&self, value: usize, order: Ordering) -> usize {
        match self {
            Self::Native(atom) => atom.fetch_add(value, order),
            Self::Modeled(atom) => atom.fetch_add(value, order),
        }
    }
}

impl AtomicU8 {
    pub(super) fn fetch_or(&self, value: u8, order: Ordering) -> u8 {
        match self {
            Self::Native(atom) => atom.fetch_or(value, order),
            Self::Modeled(atom) => atom.fetch_or(value, order),
        }
    }

    pub(super) fn fetch_and(&self, value: u8, order: Ordering) -> u8 {
        match self {
            Self::Native(atom) => atom.fetch_and(value, order),
            Self::Modeled(atom) => atom.fetch_and(value, order),
        }
    }

    pub(super) fn compare_exchange(&self, current: u8, new: u8, success: Ordering, failure: Ordering) -> Result<u8, u8> {
        match self {
            Self::Native(atom) => atom.compare_exchange(current, new, success, failure),
            Self::Modeled(atom) => atom.compare_exchange(current, new, success, failure),
        }
    }
}
