// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared I/O slab registration, per-slot exclusive locking, and intrusive
//! zero-allocation receive pools for Arty I/O drivers.
//!
//! This crate lives purely in the Arty I/O layer so `bytesbuf` stays completely
//! free of kernel buffer-registration knowledge (`RIO_BUFFERID`, `IoRing`
//! buffer indices, `io_uring` fixed buffer indices, or RIO exclusive locks).

#![deny(missing_docs)]

mod pinned;
mod recv_pool;
mod registry;

pub use pinned::{DeregisterHook, MIN_SLOT_SIZE, PinnedRegion, PinnedSlabPool, PinnedSlot};
pub use recv_pool::RecvPool;
pub use registry::{BorrowedSlotLock, MAX_REGISTERED_SLABS, OwnedSlotLock, SlabMatch, SlabRegistry};
