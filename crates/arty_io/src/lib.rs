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
//!     Ok(stream.read().await?.into_view())
//! }
//! ```
//!
//! # Recommended Pipelines
//!
//! ## Direct zero-copy `File` → `TcpStream`
//!
//! Both kernel RX (`File::read_at`, `TcpStream::read`) and application TX slab pools are
//! registered in the worker's slab registry, so forwarding a received [`BytesView`](bytesbuf::BytesView)
//! directly into [`Write::write`](bytesbuf_io::Write::write) transfers without copying.
//!
//! ```no_run
//! use std::net::SocketAddr;
//! use std::path::Path;
//!
//! use arty::task::Context;
//! use arty_io::fs::{File, OpenOptions};
//! use arty_io::net::TcpStream;
//! use bytesbuf_io::Write as _;
//!
//! async fn send_file(cx: &Context, path: &Path, addr: SocketAddr) -> std::io::Result<()> {
//!     let file = File::open(cx, path, OpenOptions::new().read(true))?;
//!     let mut stream = TcpStream::connect(cx, addr).await?;
//!     let mut offset = 0;
//!     loop {
//!         let chunk = file.read_at(offset, 65_536).await?;
//!         if chunk.is_empty() {
//!             break;
//!         }
//!         offset += chunk.len() as u64;
//!         stream.write(chunk).await?;
//!     }
//!     stream.shutdown().await
//! }
//! ```
//!
//! ## Transform / compress `File` → `TcpStream` using `tx_allocator()`
//!
//! When transforming or compressing file data before sending it on the wire, read raw
//! input into `Global` (`read_at_into`) so registered slab slots are reserved for wire-bound
//! output, and pass `stream.tx_allocator()` to your encoder or compressor (`compressors::Resources::new_in(stream.tx_allocator())`):
//!
//! ```no_run
//! use std::net::SocketAddr;
//! use std::path::Path;
//!
//! use arty::task::Context;
//! use arty_io::fs::{File, OpenOptions};
//! use arty_io::net::TcpStream;
//! use bytesbuf::BytesBuf;
//! use bytesbuf_io::Write as _;
//!
//! async fn send_transformed(cx: &Context, path: &Path, addr: SocketAddr) -> std::io::Result<()> {
//!     let file = File::open(cx, path, OpenOptions::new().read(true))?;
//!     let mut stream = TcpStream::connect(cx, addr).await?;
//!     let tx_alloc = stream.tx_allocator(); // slab-backed on RIO/io_uring, Global on IOCP/Readiness
//!     let chunk_size = tx_alloc.preferred_block_size().map_or(65_536, |n| n.get());
//!
//!     let mut offset = 0;
//!     loop {
//!         let (n, raw) = file.read_at_into(offset, chunk_size, BytesBuf::with_capacity(chunk_size)).await?;
//!         if n == 0 {
//!             break;
//!         }
//!         offset += n as u64;
//!
//!         // Output allocated from `tx_alloc` goes straight to the wire with 0 shadow copies.
//!         let mut out = BytesBuf::with_capacity_in(n, tx_alloc.clone());
//!         for slice in raw.into_view().slices() {
//!             out.put_slice(slice);
//!         }
//!         stream.write(out.into_view()).await?;
//!     }
//!     stream.shutdown().await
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

#[cfg(not(any(windows, target_os = "linux")))]
mod readiness_only {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use arty::io::{ContextHandle, Driver, DriverRole, IoContext};
    use arty::task::Context;

    use crate::config_impl::{FileBackend, IoConfig, NetBackend};

    pub(crate) struct ReadinessOnlyContext {
        net: NetBackend,
        file: FileBackend,
    }

    pub(crate) struct NoopDriver;

    impl Driver for NoopDriver {
        fn role(&self) -> DriverRole {
            DriverRole::Secondary
        }

        fn poll(&mut self, _timeout: Option<Duration>) {}

        fn wake(&self) {}

        fn shutdown(&mut self) {}
    }

    impl IoContext for ReadinessOnlyContext {
        type Config = (NetBackend, FileBackend);
        type Driver = NoopDriver;

        fn create(config: Self::Config) -> Result<(Self, Self::Driver), io::Error> {
            Ok((
                Self {
                    net: config.0,
                    file: config.1,
                },
                NoopDriver,
            ))
        }
    }

    fn resolve(config: IoConfig) -> io::Result<(NetBackend, FileBackend)> {
        let net = match config.net_backend {
            NetBackend::Auto | NetBackend::Readiness => NetBackend::Readiness,
        };
        let file = match config.file_backend {
            FileBackend::Auto | FileBackend::BlockingPool => FileBackend::BlockingPool,
        };
        Ok((net, file))
    }

    pub(crate) fn configure(cx: &Context, config: IoConfig) -> io::Result<()> {
        let (net, file) = resolve(config)?;
        // Register `arty_mio` first so it claims `DriverRole::Primary`.
        let _ = crate::arch::mio_readiness::mio_context(cx)?;
        let ran = Arc::new(AtomicBool::new(false));
        let ran_bg = Arc::clone(&ran);
        let _ = cx
            .io()
            .context::<ReadinessOnlyContext>(move || {
                ran_bg.store(true, Ordering::Release);
                Ok((net, file))
            })
            .map_err(io::Error::other)?;
        if !ran.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "arty_io was already initialized on this runtime before configure() was called",
            ));
        }
        Ok(())
    }

    pub(crate) fn context(cx: &Context) -> io::Result<ContextHandle<ReadinessOnlyContext>> {
        let _ = crate::arch::mio_readiness::mio_context(cx)?;
        cx.io()
            .context::<ReadinessOnlyContext>(|| resolve(IoConfig::default()))
            .map_err(io::Error::other)
    }

    impl ReadinessOnlyContext {
        pub(crate) fn net(&self) -> NetBackend {
            self.net
        }

        pub(crate) fn file(&self) -> FileBackend {
            self.file
        }
    }
}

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
        Ok(readiness_only::context(cx)?.net())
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
        Ok(readiness_only::context(cx)?.file())
    }
}

/// Asynchronous TCP and UDP networking.
pub mod net {
    pub use crate::tcp::{TcpConcurrentReader, TcpListener, TcpListenerBuilder, TcpReadHalf, TcpStream, TcpStreamBuilder, TcpWriteHalf};
    pub use crate::udp::{UdpSocket, UdpSocketBuilder};
}

/// Asynchronous positioned and sequential file I/O.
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
            crate::readiness_only::configure(cx, config)
        }
    }
}

/// OS-pinned slab pools and intrusive receive pools.
pub mod pool {
    pub use crate::slab::{PinnedSlabPool, RecvPool};
}
