// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! OS-pinned contiguous slab pools, lock-free [`SlabRegistry`], and zero-allocation
//! intrusive [`RecvPool`] for kernel-registered I/O backends (Winsock RIO,
//! Windows 11 `IoRing`, Linux `io_uring`).

mod pinned;
mod recv_pool;
mod registry;

pub use pinned::{DeregisterHook, MIN_SLOT_SIZE, PinnedRegion, PinnedSlabPool, PinnedSlot};
pub use recv_pool::RecvPool;
pub use registry::{BorrowedSlotLock, MAX_REGISTERED_SLABS, OwnedSlotLock, SlabMatch, SlabRegistry};
