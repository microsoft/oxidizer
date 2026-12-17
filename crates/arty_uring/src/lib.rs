// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `io_uring` backend for Arty built on native Rust 1.100 `Allocator`
//! [`bytesbuf`], [`bytesbuf_io`], [`rallocator::pinned::PinnedSlabPool`], and
//! [`arty_io_slab`].
//!
//! Supports all 4 `io_uring` I/O modes plus cancellation safety:
//! 1. **`READV` / `WRITEV`**: unregistered `BytesBuf<A>` / multi-slice `BytesView`.
//! 2. **`READ_FIXED` / `WRITE_FIXED`**: registered [`PinnedSlabPool`](rallocator::pinned::PinnedSlabPool)
//!    matched in ~1–2 ns via [`SlabRegistry`](arty_io_slab::SlabRegistry) with zero `bytesbuf` coupling.
//! 3. **`PBUF_RING`**: kernel-owned provided buffer ring backed by [`RecvPool`](arty_io_slab::RecvPool)
//!    / [`bytesbuf::RawBlockHeader`] with automatic zero-alloc re-provisioning on `BytesView` drop.
//! 4. **`SEND_ZC`**: two-stage `IORING_CQE_F_MORE` + `IORING_CQE_F_NOTIF` in both
//!    [`SendZcOrder::SameBatch`] and [`SendZcOrder::SeparateBatch`], pinning payload blocks
//!    via non-generic [`bytesbuf::MemoryGuard`] until `F_NOTIF` arrives.
//! 5. **`ASYNC_CANCEL`**: dropping a pending future submits `IORING_OP_ASYNC_CANCEL` and retains
//!    its [`bytesbuf::MemoryGuard`] until the terminal CQE.
//!
//! Includes native Linux `io_uring` syscall bindings (`#[cfg(target_os = "linux")]`) and a
//! faithful strict-invariant cross-platform ring engine so every ring invariant, TCP/UDP/File
//! workload, and `SEND_ZC` / `PBUF_RING` / `ASYNC_CANCEL` test runs natively on Windows too.

#![deny(missing_docs)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "I/O methods return standard std::io::Result"
)]

mod io_types;
#[cfg(target_os = "linux")]
mod linux_sys;
mod ring;

pub use io_types::{UringFile, UringTcpListener, UringTcpStream, UringUdpSocket};
pub use ring::{SendZcOrder, UringContext, UringDriver, UringOptions, UringStats};

