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
//! # use std::net::SocketAddr;
//! # use arty::task::Context;
//! # use arty_io::net::TcpStream;
//! # use bytesbuf::BytesView;
//! # use bytesbuf_io::{Read as _, Write as _};
//! # async fn f(cx: &Context, addr: SocketAddr) -> std::io::Result<()> {
//! let mut stream = TcpStream::connect(cx, addr).await?;
//! stream.write(BytesView::from_static(b"ping")).await?;
//! let reply = stream.read().await?.into_view();
//! # let _ = reply; Ok(()) }
//! ```
//!
//! # Recommended Pipelines
//!
//! ## Sending a file directly over TCP
//!
//! Each worker registers both its kernel RX slab pool and its application TX slab pool in the
//! same slab registry. Reading from [`File`](fs::File) with [`Read::read`](bytesbuf_io::Read::read)
//! fills a pre-registered RX slot directly from disk, and passing the resulting
//! [`BytesView`](bytesbuf::BytesView) straight to [`Write::write`](bytesbuf_io::Write::write)
//! transmits it with zero copies and zero heap allocations on registered backends (`IoRing` + RIO
//! or Linux `io_uring`).
//!
//! ```no_run
//! # use std::net::SocketAddr;
//! # use std::path::Path;
//! # use arty::task::Context;
//! # use arty_io::fs::{File, OpenOptions};
//! # use arty_io::net::TcpStream;
//! # use bytesbuf_io::{Read as _, Write as _};
//! # async fn f(cx: &Context, path: &Path, addr: SocketAddr) -> std::io::Result<()> {
//! let mut file = File::open(cx, path, OpenOptions::new().read(true))?;
//! let mut stream = TcpStream::connect(cx, addr).await?;
//! loop {
//!     let chunk = file.read().await?.into_view();
//!     if chunk.is_empty() {
//!         break;
//!     }
//!     stream.write(chunk).await?;
//! }
//! # Ok(()) }
//! ```
//!
//! ## Transforming or compressing a file before sending
//!
//! When raw file bytes are transformed or compressed before hitting the wire, they never need
//! to occupy registered slab slots. Read the raw input into a standard `Global` buffer via
//! [`Read::read_into`](bytesbuf_io::Read::read_into), and pass
//! [`stream.tx_allocator()`](bytesbuf_io::Write::tx_allocator) to your encoder or compressor
//! (such as `compressors::Resources::new_in(stream.tx_allocator())`). That allocates only the
//! wire-bound output from the worker's registered TX pool on RIO/`io_uring` — while staying on
//! `Global` with zero pinned memory on IOCP and Readiness — and keeps the RX pool isolated so
//! heavy TX traffic can never starve receives.
//!
//! ```no_run
//! # use std::net::SocketAddr;
//! # use std::path::Path;
//! # use arty::task::Context;
//! # use arty_io::fs::{File, OpenOptions};
//! # use arty_io::net::TcpStream;
//! # use bytesbuf::BytesBuf;
//! # use bytesbuf_io::{Read as _, Write as _};
//! # async fn f(cx: &Context, path: &Path, addr: SocketAddr) -> std::io::Result<()> {
//! let mut file = File::open(cx, path, OpenOptions::new().read(true))?;
//! let mut stream = TcpStream::connect(cx, addr).await?;
//! let tx_alloc = stream.tx_allocator(); // slab-backed on RIO/io_uring, Global on IOCP/Readiness
//!
//! let (_, raw) = file.read_into(BytesBuf::with_capacity(65_536)).await?;
//! let out = BytesBuf::from_slice_in(raw.into_view().first_slice(), tx_alloc).into_view();
//! stream.write(out).await?;
//! # Ok(()) }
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
    use std::task::Waker;

    use arty::io::ContextHandle;
    use arty::task::Context;
    use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
    use thread_aware::{Thread, ThreadAware};

    use crate::config_impl::{FileBackend, IoConfig, NetBackend};

    #[derive(Clone, Debug)]
    pub(crate) struct ReadinessOnlyContext {
        net: NetBackend,
        file: FileBackend,
    }

    impl ThreadAware for ReadinessOnlyContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    pub(crate) struct NoopDriver;

    impl Driver for NoopDriver {
        fn waker(&self) -> Waker {
            Waker::noop().clone()
        }

        fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
            Ok(())
        }

        fn shutdown(self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    impl IoContext for ReadinessOnlyContext {
        type ContextOptions = (NetBackend, FileBackend);
        type Driver = NoopDriver;

        fn new((net, file): Self::ContextOptions) -> Self {
            Self { net, file }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(NoopDriver)
        }
    }

    fn resolve(config: IoConfig) -> (NetBackend, FileBackend) {
        let net = match config.net {
            NetBackend::Auto | NetBackend::Readiness => NetBackend::Readiness,
        };
        let file = match config.file {
            FileBackend::Auto | FileBackend::BlockingPool => FileBackend::BlockingPool,
        };
        (net, file)
    }

    pub(crate) fn configure(cx: &Context, config: IoConfig) -> io::Result<()> {
        let (net, file) = resolve(config);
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
            .context::<ReadinessOnlyContext>(|| Ok(resolve(IoConfig::default())))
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

pub(crate) fn resolved_net_backend_for_addr(cx: &Context, addr: std::net::SocketAddr) -> io::Result<NetBackend> {
    #[cfg(windows)]
    {
        let win = arch::windows::windows_context(cx)?;
        Ok(win.shared()?.resolved_net_backend_for_addr(addr))
    }
    #[cfg(target_os = "linux")]
    {
        let lin = arch::linux::linux_context(cx)?;
        Ok(lin.resolved_net_backend_for_addr(addr))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = addr;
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
