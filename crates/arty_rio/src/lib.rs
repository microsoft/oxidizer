// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Winsock Registered I/O (RIO) TCP/UDP + Windows 11 `IoRing` v3 File
//! driver for Arty, sharing ONE [`rallocator::pinned::PinnedSlabPool`] across
//! BOTH kernel rings via [`arty_io_slab::SlabRegistry`] with zero `bytesbuf`
//! coupling.
//!
//! Features:
//! - One contiguous OS-pinned [`PinnedSlabPool`](rallocator::pinned::PinnedSlabPool)
//!   registered once with Winsock RIO (`RIORegisterBuffer`) AND simultaneously
//!   with Windows 11 `IoRing` v3 (`BuildIoRingRegisterBuffers`), enabling
//!   verified Disk (`IoRing`) -> Network (`RIO`) zero-copy transfers.
//! - Per-slot `AtomicBool` exclusive RIO locking via [`SlabRegistry`](arty_io_slab::SlabRegistry)
//!   with automatic shadow-copy fallback for unregistered or concurrently
//!   shared/cloned [`BytesView`](bytesbuf::BytesView) buffers (direct parity
//!   with `ox-sdk`'s `IoMemoryMeta::try_lock`, without any `BlockMeta` or
//!   `dyn Any` inside `bytesbuf`).
//! - Pre-posted RIO UDP (`RIOReceiveEx` + RIO-registered `SOCKADDR_INET` slab).
//! - Pipelined [`RioConcurrentReader`] keeping N `RIOReceive` calls posted in
//!   the request queue simultaneously.

#![deny(missing_docs)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "I/O methods return standard std::io::Result"
)]

#[cfg(windows)]
mod driver;
#[cfg(windows)]
mod ioring;
#[cfg(windows)]
mod tcp;
#[cfg(windows)]
mod udp;

#[cfg(windows)]
pub use driver::{RioContext, RioDriver, RioOptions, RioStats};
#[cfg(windows)]
pub use ioring::{IoRingEngine, IoRingFile};
#[cfg(windows)]
pub use tcp::{RioConcurrentReader, RioTcpListener, RioTcpReadHalf, RioTcpStream, RioTcpWriteHalf};
#[cfg(windows)]
pub use udp::RioUdpSocket;

