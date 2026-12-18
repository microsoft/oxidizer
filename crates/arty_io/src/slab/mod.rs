// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! OS-pinned contiguous slab pools, lock-free [`SlabRegistry`], and zero-allocation
//! intrusive [`RecvPool`] for kernel-registered I/O backends (Winsock RIO,
//! Windows 11 `IoRing`, Linux `io_uring`).

mod pinned;
mod recv_pool;
mod registry;

#[cfg(windows)]
pub(crate) use pinned::PinnedRegion;
pub use pinned::PinnedSlabPool;
pub use recv_pool::RecvPool;
#[cfg(windows)]
pub(crate) use registry::BorrowedSlotLock;
#[cfg(any(test, windows, target_os = "linux"))]
pub(crate) use registry::SlabRegistry;
