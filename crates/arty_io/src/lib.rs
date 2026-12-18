// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Asynchronous TCP, UDP, and positioned file I/O for [`arty`].
//!
//! Uses [`bytesbuf`] and [`bytesbuf_io`] buffers and traits across four modules:
//!
//! - [`net`] — [`TcpListener`](net::TcpListener), [`TcpStream`](net::TcpStream),
//!   [`UdpSocket`](net::UdpSocket), split halves, and pipelined concurrent readers.
//! - [`fs`] — [`File`](fs::File), [`OpenOptions`](fs::OpenOptions), and [`DirectIo`](fs::DirectIo).
//! - [`config`] — optional startup backend and slab configuration ([`configure`](config::configure)).
//! - [`pool`] — [`PinnedSlabPool`](pool::PinnedSlabPool) and [`RecvPool`](pool::RecvPool).
//!
//! # Example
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

use std::io;

use arty::task::Context;

use crate::config_impl::{FileBackend, NetBackend};

pub(crate) fn resolved_net_backend(cx: &Context) -> io::Result<NetBackend> {
    #[cfg(windows)]
    {
        let win = arch::windows::windows_context(cx)?;
        Ok(win.shared()?.resolved_net_backend())
    }
    #[cfg(target_os = "linux")]
    {
        let lin = arch::linux::linux_context(cx)?;
        Ok(lin.resolved_net_backend())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = cx;
        Ok(NetBackend::Readiness)
    }
}

pub(crate) fn resolved_file_backend(cx: &Context) -> io::Result<FileBackend> {
    #[cfg(windows)]
    {
        let win = arch::windows::windows_context(cx)?;
        Ok(win.shared()?.resolved_file_backend())
    }
    #[cfg(target_os = "linux")]
    {
        let lin = arch::linux::linux_context(cx)?;
        Ok(lin.resolved_file_backend())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = cx;
        Ok(FileBackend::BlockingPool)
    }
}

/// Asynchronous TCP and UDP networking.
pub mod net {
    pub use crate::tcp::{TcpConcurrentReader, TcpListener, TcpListenerBuilder, TcpReadHalf, TcpStream, TcpStreamBuilder, TcpWriteHalf};
    pub use crate::udp::{UdpSocket, UdpSocketBuilder};
}

/// Asynchronous positioned file I/O.
///
/// Supports Windows 11 `IoRing` v3, overlapped IOCP (including direct 4 KiB DMA),
/// and Arty's blocking worker pool.
pub mod fs {
    pub use crate::config_impl::DirectIo;
    pub use crate::file::{File, OpenOptions};
}

/// Optional runtime-wide I/O backend and slab configuration.
pub mod config {
    use std::io;

    use arty::task::Context;

    pub use crate::config_impl::{FileBackend, IoConfig, NetBackend};

    /// Configures runtime-wide default I/O backends and slabs.
    ///
    /// Calling `configure` is optional; if omitted, the first I/O call initializes
    /// the runtime with [`IoConfig::default()`].
    ///
    /// Call `configure` once at startup before creating endpoints. Returns
    /// `Err(ErrorKind::AlreadyExists)` if `arty_io` was already initialized on this runtime.
    pub fn configure(cx: &Context, config: IoConfig) -> io::Result<()> {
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
            Ok(())
        }
    }
}

/// OS-pinned slab pools and intrusive receive pools.
pub mod pool {
    pub use crate::slab::{PinnedSlabPool, RecvPool};
}
