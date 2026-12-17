// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Win32 IOCP TCP, UDP, and File driver for Arty built on native
//! Rust 1.100 `Allocator` [`bytesbuf`] and [`bytesbuf_io`].
//!
//! Features:
//! - [`IocpContext`] / [`IocpDriver`] implementing [`arty_io_core::IoContext`]
//!   and [`arty_io_core::Driver`] in both `Primary` and `Secondary` roles.
//! - `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS` fast path (zero IOCP round-trip on
//!   synchronous completions).
//! - Cancellation safety via `CancelIoEx` + non-generic [`bytesbuf::MemoryGuard`].
//! - TCP (`AcceptEx`, `ConnectEx`, direct `MaybeUninit` `WSARecv`, vectored
//!   `WSASend`, split halves, and pipelined [`IocpConcurrentReader`]).
//! - UDP (`WSARecvFrom` / `WSASendTo`).
//! - File (buffered overlapped `ReadFile`/`WriteFile` AND `FILE_FLAG_NO_BUFFERING`
//!   4 KiB zero-copy DMA with automatic aligned bounce fallback).

#![deny(missing_docs)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "I/O methods return standard std::io::Result"
)]

#[cfg(windows)]
mod driver;
#[cfg(windows)]
mod file;
#[cfg(windows)]
mod tcp;
#[cfg(windows)]
mod udp;

#[cfg(windows)]
pub use driver::{IocpContext, IocpDriver, IocpOptions};
#[cfg(windows)]
pub use file::IocpFile;
#[cfg(windows)]
pub use tcp::{IocpConcurrentReader, IocpTcpListener, IocpTcpReadHalf, IocpTcpStream, IocpTcpWriteHalf};
#[cfg(windows)]
pub use udp::IocpUdpSocket;

/// Default read buffer size used by `Read::read_any` when no [`RecvPool`](arty_io_slab::RecvPool) is attached.
pub const DEFAULT_READ_CHUNK_SIZE: usize = 64 * 1024;

