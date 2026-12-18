// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async TCP, UDP, and File I/O for [`arty`] built cleanly
//! on native Rust 1.100 `Allocator` [`bytesbuf`] and [`bytesbuf_io`].
//!
//! Organized into four thematic modules mirroring `std` / `tokio` (with no
//! intra-crate re-exports — every public item lives at one canonical path):
//!
//! - [`net`] — [`TcpListener`](net::TcpListener), [`TcpStream`](net::TcpStream),
//!   [`UdpSocket`](net::UdpSocket), builders, split halves, concurrent readers,
//!   and [`NetBackend`](net::NetBackend).
//! - [`fs`] — [`File`](fs::File), [`OpenOptions`](fs::OpenOptions),
//!   [`DirectIo`](fs::DirectIo), and [`FileBackend`](fs::FileBackend).
//! - [`config`] — optional runtime-wide backend/slab configuration ([`configure`](config::configure))
//!   and active-backend / zero-copy diagnostics.
//! - [`pool`] — [`PinnedSlabPool`](pool::PinnedSlabPool) and [`RecvPool`](pool::RecvPool)
//!   for zero-copy registered I/O buffers.
//!
//! # Zero-ceremony defaults
//!
//! ```no_run
//! use std::net::SocketAddr;
//!
//! use arty::task::Context;
//! use arty_io::net::TcpStream;
//! use bytesbuf::BytesView;
//! use bytesbuf_io::{Read as _, Write as _};
//!
//! async fn roundtrip(cx: &Context, addr: SocketAddr) -> std::io::Result<BytesView> {
//!     let mut stream = TcpStream::connect(cx, addr).await?;
//!     stream.write(BytesView::from_static(b"ping")).await?;
//!     Ok(stream.read_any().await?.into_view())
//! }
//! ```

#![deny(missing_docs)]
#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    reason = "I/O methods return standard std::io::Result"
)]

mod arch;
mod config_impl;
mod file;
mod slab;
mod tcp;
mod udp;

/// Asynchronous TCP and UDP networking.
pub mod net {
    pub use crate::config_impl::NetBackend;
    pub use crate::tcp::{TcpConcurrentReader, TcpListener, TcpListenerBuilder, TcpReadHalf, TcpStream, TcpStreamBuilder, TcpWriteHalf};
    pub use crate::udp::{UdpSocket, UdpSocketBuilder};
}

/// Asynchronous positioned file I/O.
///
/// Supports Windows 11 `IoRing` v3, overlapped IOCP (including direct 4 KiB DMA),
/// and Arty's blocking worker pool.
pub mod fs {
    pub use crate::config_impl::{DirectIo, FileBackend};
    pub use crate::file::{File, OpenOptions};
}

/// Optional runtime-wide I/O configuration and diagnostics.
pub mod config {
    use std::io;

    use arty::task::Context;

    pub use crate::config_impl::{ActiveBackends, IoConfig, IoConfigBuilder, RegisteredIoStats, SlabConfig};
    #[cfg(not(any(windows, target_os = "linux")))]
    use crate::fs::FileBackend;
    #[cfg(not(any(windows, target_os = "linux")))]
    use crate::net::NetBackend;

    /// Configures runtime-wide default I/O backends and slabs.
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
            crate::arch::windows::configure_windows(cx, config)
        }
        #[cfg(target_os = "linux")]
        {
            crate::arch::linux::configure_linux(cx, config)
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

    /// Reports the active default backends for this runtime.
    pub fn active_backends(cx: &Context) -> io::Result<ActiveBackends> {
        #[cfg(windows)]
        {
            let win = crate::arch::windows::windows_context(cx)?;
            Ok(win.shared()?.active_backends())
        }
        #[cfg(target_os = "linux")]
        {
            let lin = crate::arch::linux::linux_context(cx)?;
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

    /// Returns the runtime's shared [`PinnedSlabPool`](crate::pool::PinnedSlabPool).
    ///
    /// Available on registered-buffer platforms (Windows RIO / `IoRing` and Linux `io_uring`).
    /// Allocating buffers with `BytesBuf::with_capacity_in(n, pool)` places payload
    /// bytes directly inside kernel-registered memory for zero-copy sends without
    /// `bytesbuf` needing any I/O-registration knowledge.
    pub fn slab_pool(cx: &Context) -> io::Result<Option<crate::pool::PinnedSlabPool>> {
        #[cfg(windows)]
        {
            let win = crate::arch::windows::windows_context(cx)?;
            Ok(Some(win.shared()?.slab_pool.clone()))
        }
        #[cfg(target_os = "linux")]
        {
            let lin = crate::arch::linux::linux_context(cx)?;
            Ok(lin.slab_pool())
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = cx;
            Ok(None)
        }
    }

    /// Returns zero-copy vs shadow-copy registered I/O stats.
    ///
    /// Reports diagnostics for registered backends (Winsock RIO on Windows; `io_uring`
    /// fixed buffers on Linux).
    pub fn registered_io_stats(cx: &Context) -> io::Result<RegisteredIoStats> {
        #[cfg(windows)]
        {
            let win = crate::arch::windows::windows_context(cx)?;
            Ok(win.shared()?.rio_stats())
        }
        #[cfg(not(windows))]
        {
            let _ = cx;
            Ok(RegisteredIoStats::default())
        }
    }
}

/// OS-pinned slab pools and intrusive receive pools.
pub mod pool {
    pub use crate::slab::{PinnedSlabPool, RecvPool};
}
