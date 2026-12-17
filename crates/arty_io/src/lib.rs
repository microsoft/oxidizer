// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async TCP, UDP, and File I/O for [`arty`] built cleanly
//! on native Rust 1.100 `Allocator` [`bytesbuf`] and [`bytesbuf_io`].
//!
//! # Zero-ceremony defaults
//!
//! Callers use one set of platform-independent types — [`TcpListener`],
//! [`TcpStream`], [`UdpSocket`], and [`File`] — with `&arty::task::Context`:
//!
//! ```no_run
//! use std::net::SocketAddr;
//!
//! use arty::task::Context;
//! use bytesbuf::BytesView;
//! use bytesbuf_io::{Read as _, Write as _};
//!
//! async fn roundtrip(cx: &Context, addr: SocketAddr) -> std::io::Result<BytesView> {
//!     let mut stream = arty_io::TcpStream::connect(cx, addr).await?;
//!     stream.write(BytesView::from_static(b"ping")).await?;
//!     Ok(stream.read_any().await?.into_view())
//! }
//! ```
//!
//! # Backend selection & coexistence
//!
//! Platform backends live in private `arch/` modules and are selected at runtime
//! with zero non-additive Cargo features and zero `dyn` overhead on the handle:
//!
//! - **Per-endpoint override**: use [`TcpStream::builder`], [`TcpListener::builder`],
//!   [`UdpSocket::builder`], or [`OpenOptions::backend`] to pick a specific backend
//!   (e.g., `NetBackend::Rio` for a latency-critical socket alongside ordinary
//!   `NetBackend::Iocp` sockets — on Windows both multiplex onto **one** primary
//!   IOCP port with zero extra OS waiter threads!).
//! - **Optional runtime-wide override**: call [`configure`] once at runtime startup
//!   before opening endpoints to override the default backend or slab pool size for
//!   all callers using the default `Auto` constructors.

#![deny(missing_docs)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "I/O methods return standard std::io::Result"
)]

mod arch;
mod config;
mod file;
pub mod slab;
mod tcp;
mod udp;

use std::io;

use arty::task::Context;

pub use config::{
    ActiveBackends, DEFAULT_READ_CHUNK_SIZE, DirectIo, FileBackend, IoConfig, IoConfigBuilder, NetBackend, RegisteredIoStats, SlabConfig,
};
pub use file::{File, OpenOptions};
pub use tcp::{TcpConcurrentReader, TcpListener, TcpListenerBuilder, TcpReadHalf, TcpStream, TcpStreamBuilder, TcpWriteHalf};
pub use udp::{UdpSocket, UdpSocketBuilder};

/// Optionally configures runtime-wide default I/O backends and slab sizing for
/// this Arty runtime.
///
/// Calling `configure` is **not required** — if omitted, the first `arty_io` call
/// lazily initializes the runtime with [`IoConfig::default()`] (`Auto` probing).
///
/// Call `configure` once at startup before any `arty_io` endpoint is created.
/// Returns `Err(ErrorKind::AlreadyExists)` if `arty_io` was already initialized
/// on this runtime so custom configuration is never silently ignored.
pub fn configure(cx: &Context, config: IoConfig) -> io::Result<ActiveBackends> {
    #[cfg(windows)]
    {
        arch::windows::configure_windows(cx, config)
    }
    #[cfg(target_os = "linux")]
    {
        arch::linux::configure_linux(cx, config)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (cx, config);
        Ok(ActiveBackends {
            net: NetBackend::Readiness,
            file: FileBackend::BlockingPool,
            registered_slab_available: false,
        })
    }
}

/// Reports the concrete default backends active on this Arty runtime.
pub fn active_backends(cx: &Context) -> io::Result<ActiveBackends> {
    #[cfg(windows)]
    {
        let win = arch::windows::windows_context(cx)?;
        Ok(win.shared()?.active_backends())
    }
    #[cfg(target_os = "linux")]
    {
        let lin = arch::linux::linux_context(cx)?;
        Ok(lin.active())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = cx;
        Ok(ActiveBackends {
            net: NetBackend::Readiness,
            file: FileBackend::BlockingPool,
            registered_slab_available: false,
        })
    }
}

/// Returns the runtime's shared registered [`PinnedSlabPool`](slab::PinnedSlabPool),
/// when available (Windows RIO / `IoRing` and Linux `io_uring`).
///
/// Allocating buffers with `BytesBuf::with_capacity_in(n, pool)` places payload
/// bytes directly inside kernel-registered memory for zero-copy sends without
/// `bytesbuf` needing any I/O-registration knowledge.
pub fn slab_pool(cx: &Context) -> io::Result<Option<slab::PinnedSlabPool>> {
    #[cfg(windows)]
    {
        let win = arch::windows::windows_context(cx)?;
        Ok(Some(win.shared()?.slab_pool.clone()))
    }
    #[cfg(target_os = "linux")]
    {
        let lin = arch::linux::linux_context(cx)?;
        Ok(lin.slab_pool())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = cx;
        Ok(None)
    }
}

/// Returns zero-copy vs shadow-copy diagnostics for registered backends
/// (Winsock RIO on Windows; `io_uring` fixed buffers on Linux).
pub fn registered_io_stats(cx: &Context) -> io::Result<RegisteredIoStats> {
    #[cfg(windows)]
    {
        let win = arch::windows::windows_context(cx)?;
        Ok(win.shared()?.rio_stats())
    }
    #[cfg(not(windows))]
    {
        let _ = cx;
        Ok(RegisteredIoStats::default())
    }
}
