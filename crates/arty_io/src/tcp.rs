// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async TCP listener, stream, split halves, and pipelined
//! concurrent reader.

use std::alloc::Allocator;
use std::io;
use std::net::SocketAddr;

use arty::task::Context;
use bytesbuf::alloc::BufferAllocator;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read, Write};

#[cfg(target_os = "linux")]
use crate::arch::linux::uring::{UringConcurrentReader, UringTcpListener, UringTcpReadHalf, UringTcpStream, UringTcpWriteHalf};
use crate::arch::mio_readiness::{MioTcpListener, MioTcpReadHalf, MioTcpStream, MioTcpWriteHalf};
#[cfg(windows)]
use crate::arch::windows::iocp::{IocpConcurrentReader, IocpTcpListener, IocpTcpReadHalf, IocpTcpStream, IocpTcpWriteHalf};
#[cfg(windows)]
use crate::arch::windows::rio::{RioConcurrentReader, RioTcpListener, RioTcpReadHalf, RioTcpStream, RioTcpWriteHalf};
#[cfg(windows)]
use crate::config_impl::DEFAULT_READ_CHUNK_SIZE;
use crate::config_impl::NetBackend;
use crate::slab::RecvPool;

#[derive(Debug)]
enum ListenerInner {
    #[cfg(windows)]
    Iocp(IocpTcpListener),
    #[cfg(windows)]
    Rio(RioTcpListener),
    #[cfg(target_os = "linux")]
    IoUring(UringTcpListener),
    Readiness(MioTcpListener),
}

#[derive(Debug)]
enum StreamInner {
    #[cfg(windows)]
    Iocp(IocpTcpStream),
    #[cfg(windows)]
    Rio(RioTcpStream),
    #[cfg(target_os = "linux")]
    IoUring(UringTcpStream),
    Readiness(MioTcpStream),
}

#[derive(Debug)]
enum ReadHalfInner {
    #[cfg(windows)]
    Iocp(IocpTcpReadHalf),
    #[cfg(windows)]
    Rio(RioTcpReadHalf),
    #[cfg(target_os = "linux")]
    IoUring(UringTcpReadHalf),
    Readiness(MioTcpReadHalf),
}

#[derive(Debug)]
enum WriteHalfInner {
    #[cfg(windows)]
    Iocp(IocpTcpWriteHalf),
    #[cfg(windows)]
    Rio(RioTcpWriteHalf),
    #[cfg(target_os = "linux")]
    IoUring(UringTcpWriteHalf),
    Readiness(MioTcpWriteHalf),
}

#[derive(Debug)]
enum ConcurrentReaderInner {
    #[cfg(windows)]
    Iocp(IocpConcurrentReader),
    #[cfg(windows)]
    Rio(RioConcurrentReader),
    #[cfg(target_os = "linux")]
    IoUring(UringConcurrentReader),
    Readiness(MioTcpReadHalf),
}

/// Unified async TCP listener.
#[derive(Debug)]
pub struct TcpListener {
    inner: ListenerInner,
}

/// Builder for configuring a [`TcpListener`].
#[derive(Debug)]
pub struct TcpListenerBuilder<'a> {
    cx: &'a Context,
    recv_pool: Option<RecvPool>,
}

impl TcpListenerBuilder<'_> {
    /// Attaches a custom [`RecvPool`] for accepted streams.
    #[must_use]
    pub fn recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Binds and starts listening on `addr`.
    pub fn bind(self, addr: SocketAddr) -> io::Result<TcpListener> {
        let backend = crate::resolved_net_backend_for_addr(self.cx, addr)?;
        let inner = match backend {
            #[cfg(windows)]
            NetBackend::Iocp | NetBackend::Auto => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                ListenerInner::Iocp(IocpTcpListener::bind(win, addr, self.recv_pool)?)
            }
            #[cfg(windows)]
            NetBackend::Rio => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                ListenerInner::Rio(RioTcpListener::bind(win, addr, self.recv_pool)?)
            }
            NetBackend::Readiness => ListenerInner::Readiness(MioTcpListener::bind(self.cx, addr, self.recv_pool)?),
            #[cfg(target_os = "linux")]
            NetBackend::IoUring => {
                let lin = crate::arch::linux::linux_context(self.cx)?;
                ListenerInner::IoUring(UringTcpListener::bind(lin.uring()?, addr, self.recv_pool)?)
            }
            #[cfg(not(windows))]
            NetBackend::Auto => ListenerInner::Readiness(MioTcpListener::bind(self.cx, addr, self.recv_pool)?),
        };
        Ok(TcpListener { inner })
    }
}

impl TcpListener {
    /// Binds a TCP listener on `addr` with the default backend.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        Self::builder(cx).bind(addr)
    }

    /// Starts building a [`TcpListener`] with custom options.
    #[must_use]
    pub const fn builder(cx: &Context) -> TcpListenerBuilder<'_> {
        TcpListenerBuilder { cx, recv_pool: None }
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            #[cfg(windows)]
            ListenerInner::Iocp(l) => l.local_addr(),
            #[cfg(windows)]
            ListenerInner::Rio(l) => l.local_addr(),
            #[cfg(target_os = "linux")]
            ListenerInner::IoUring(l) => l.local_addr(),
            ListenerInner::Readiness(l) => l.local_addr(),
        }
    }

    /// Accepts one incoming TCP connection.
    pub async fn accept(&mut self) -> io::Result<(TcpStream, SocketAddr)> {
        match &mut self.inner {
            #[cfg(windows)]
            ListenerInner::Iocp(l) => {
                let (s, peer) = l.accept().await?;
                Ok((
                    TcpStream {
                        inner: StreamInner::Iocp(s),
                    },
                    peer,
                ))
            }
            #[cfg(windows)]
            ListenerInner::Rio(l) => {
                let (s, peer) = l.accept().await?;
                Ok((
                    TcpStream {
                        inner: StreamInner::Rio(s),
                    },
                    peer,
                ))
            }
            #[cfg(target_os = "linux")]
            ListenerInner::IoUring(l) => {
                let (s, peer) = l.accept().await?;
                Ok((
                    TcpStream {
                        inner: StreamInner::IoUring(s),
                    },
                    peer,
                ))
            }
            ListenerInner::Readiness(l) => {
                let (s, peer) = l.accept().await?;
                Ok((
                    TcpStream {
                        inner: StreamInner::Readiness(s),
                    },
                    peer,
                ))
            }
        }
    }
}

/// Unified full-duplex async TCP stream.
///
/// Implements [`bytesbuf_io::Read`] and [`bytesbuf_io::Write`].
///
/// # Choosing how to read and write
///
/// * **Standard request/response or sequential traffic** — call [`Read::read`] *(preferred)*
///   and [`Write::write`] directly on the stream. Use [`Read::read_into`] or
///   [`Read::read_at_most_into`] only when appending into an existing buffer or capping read
///   length.
/// * **Concurrent full-duplex traffic** — call [`into_split`](Self::into_split) to read and
///   write simultaneously from separate tasks.
/// * **High-throughput bulk downloads** — call
///   [`into_concurrent_reader`](Self::into_concurrent_reader) to keep multiple receive buffers
///   posted in flight simultaneously on supported backends (see [`TcpConcurrentReader`]).
/// * **Closing gracefully** — prefer awaiting [`shutdown`](Self::shutdown) before dropping the
///   stream so all queued writes flush cleanly.
#[derive(Debug)]
pub struct TcpStream {
    inner: StreamInner,
}

/// Builder for configuring a [`TcpStream`] connection.
#[derive(Debug)]
pub struct TcpStreamBuilder<'a> {
    cx: &'a Context,
    nodelay: Option<bool>,
    linger_zero: bool,
    recv_pool: Option<RecvPool>,
}

impl TcpStreamBuilder<'_> {
    /// Configures `TCP_NODELAY` immediately after connecting.
    #[must_use]
    pub const fn nodelay(mut self, nodelay: bool) -> Self {
        self.nodelay = Some(nodelay);
        self
    }

    /// Configures `SO_LINGER { onoff: 1, linger: 0 }`.
    ///
    /// Useful in benchmarks to avoid `TIME_WAIT` socket exhaustion.
    #[must_use]
    pub const fn linger_zero(mut self, enabled: bool) -> Self {
        self.linger_zero = enabled;
        self
    }

    /// Attaches a custom [`RecvPool`] used by [`Read::read`].
    #[must_use]
    pub fn recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Connects asynchronously to `addr`.
    pub async fn connect(self, addr: SocketAddr) -> io::Result<TcpStream> {
        let backend = crate::resolved_net_backend_for_addr(self.cx, addr)?;
        let inner = match backend {
            #[cfg(windows)]
            NetBackend::Iocp | NetBackend::Auto => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                StreamInner::Iocp(IocpTcpStream::connect(win, addr, self.recv_pool).await?)
            }
            #[cfg(windows)]
            NetBackend::Rio => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                StreamInner::Rio(RioTcpStream::connect(win, addr, self.recv_pool).await?)
            }
            NetBackend::Readiness => StreamInner::Readiness(MioTcpStream::connect(self.cx, addr, self.recv_pool).await?),
            #[cfg(target_os = "linux")]
            NetBackend::IoUring => {
                let lin = crate::arch::linux::linux_context(self.cx)?;
                StreamInner::IoUring(UringTcpStream::connect(lin.uring()?, addr, self.recv_pool).await?)
            }
            #[cfg(not(windows))]
            NetBackend::Auto => StreamInner::Readiness(MioTcpStream::connect(self.cx, addr, self.recv_pool).await?),
        };
        let stream = TcpStream { inner };
        if let Some(nodelay) = self.nodelay {
            stream.set_nodelay(nodelay)?;
        }
        if self.linger_zero {
            let _ = stream.set_linger_zero();
        }
        Ok(stream)
    }
}

impl TcpStream {
    /// Connects asynchronously to `addr` with the default backend.
    pub async fn connect(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        Self::builder(cx).connect(addr).await
    }

    /// Starts building a [`TcpStream`] with custom options.
    #[must_use]
    pub const fn builder(cx: &Context) -> TcpStreamBuilder<'_> {
        TcpStreamBuilder {
            cx,
            nodelay: None,
            linger_zero: false,
            recv_pool: None,
        }
    }

    /// Returns the preferred allocator for outgoing buffers written to this stream.
    ///
    /// Returns a slab-backed [`BufferAllocator`] carrying the worker TX pool's slot size
    /// as [`preferred_block_size`](BufferAllocator::preferred_block_size) on pooled
    /// backends (Windows IOCP and RIO, Linux `io_uring`), and [`BufferAllocator::global()`]
    /// on the Readiness backend.
    #[must_use]
    pub fn tx_allocator(&self) -> BufferAllocator {
        match &self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.tx_allocator(),
            #[cfg(windows)]
            StreamInner::Rio(s) => s.tx_allocator(),
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.tx_allocator(),
            StreamInner::Readiness(_) => BufferAllocator::global(),
        }
    }

    /// Enables or disables `TCP_NODELAY`.
    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        match &self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.set_nodelay(nodelay),
            #[cfg(windows)]
            StreamInner::Rio(s) => s.set_nodelay(nodelay),
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.set_nodelay(nodelay),
            StreamInner::Readiness(s) => s.set_nodelay(nodelay),
        }
    }

    /// Sets `SO_LINGER { onoff: 1, linger: 0 }` where supported.
    pub fn set_linger_zero(&self) -> io::Result<()> {
        match &self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.set_linger_zero(),
            #[cfg(windows)]
            StreamInner::Rio(s) => s.set_linger_zero(),
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.set_linger_zero(),
            StreamInner::Readiness(_) => Ok(()),
        }
    }

    /// Returns the remote peer address.
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.peer_addr(),
            #[cfg(windows)]
            StreamInner::Rio(s) => s.peer_addr(),
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.peer_addr(),
            StreamInner::Readiness(s) => s.peer_addr(),
        }
    }

    /// Returns the local bound socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.local_addr(),
            #[cfg(windows)]
            StreamInner::Rio(s) => s.local_addr(),
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.local_addr(),
            StreamInner::Readiness(s) => s.local_addr(),
        }
    }

    /// Gracefully shuts down the connection asynchronously.
    ///
    /// Preferred way to finish writing and flush queued send bytes before closing.
    ///
    /// # Platform notes
    ///
    /// *Platform-specific behavior below is informational and may change in future releases.*
    ///
    /// Issues overlapped `DisconnectEx` on Windows IOCP/RIO, `IORING_OP_SHUTDOWN` on Linux
    /// `io_uring`, and `Shutdown::Write` on readiness sockets.
    pub async fn shutdown(&mut self) -> io::Result<()> {
        match &mut self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.shutdown().await,
            #[cfg(windows)]
            StreamInner::Rio(s) => s.shutdown().await,
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.shutdown().await,
            StreamInner::Readiness(s) => s.shutdown_write(),
        }
    }

    /// Synchronously shuts down the write half of the TCP connection.
    ///
    /// Prefer [`shutdown`](Self::shutdown) in async code; use this only in synchronous
    /// contexts where awaiting is not possible.
    ///
    /// # Platform notes
    ///
    /// *Platform-specific behavior below is informational and may change in future releases.*
    ///
    /// On Windows RIO sockets, graceful close requires asynchronous [`shutdown`](Self::shutdown)
    /// (`DisconnectEx`).
    pub fn shutdown_write(&self) -> io::Result<()> {
        match &self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.shutdown_write(),
            #[cfg(windows)]
            StreamInner::Rio(s) => s.shutdown_write(),
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.shutdown_write(),
            StreamInner::Readiness(s) => s.shutdown_write(),
        }
    }

    /// Splits into independent full-duplex read and write halves.
    #[must_use]
    pub fn into_split(self) -> (TcpReadHalf, TcpWriteHalf) {
        match self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => {
                let (r, w) = s.into_split();
                (
                    TcpReadHalf {
                        inner: ReadHalfInner::Iocp(r),
                    },
                    TcpWriteHalf {
                        inner: WriteHalfInner::Iocp(w),
                    },
                )
            }
            #[cfg(windows)]
            StreamInner::Rio(s) => {
                let (r, w) = s.into_split();
                (
                    TcpReadHalf {
                        inner: ReadHalfInner::Rio(r),
                    },
                    TcpWriteHalf {
                        inner: WriteHalfInner::Rio(w),
                    },
                )
            }
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => {
                let (r, w) = s.into_split();
                (
                    TcpReadHalf {
                        inner: ReadHalfInner::IoUring(r),
                    },
                    TcpWriteHalf {
                        inner: WriteHalfInner::IoUring(w),
                    },
                )
            }
            StreamInner::Readiness(s) => {
                let (r, w) = s.into_split();
                (
                    TcpReadHalf {
                        inner: ReadHalfInner::Readiness(r),
                    },
                    TcpWriteHalf {
                        inner: WriteHalfInner::Readiness(w),
                    },
                )
            }
        }
    }

    /// Splits into a [`TcpConcurrentReader`] and [`TcpWriteHalf`].
    ///
    /// Unlike an ordinary [`TcpStream`] or [`TcpReadHalf`] (which posts one receive buffer at
    /// a time and pins no memory while idle), the returned [`TcpConcurrentReader`] can keep up to
    /// `in_flight` receive buffers pre-posted simultaneously on backends that support ordered
    /// multi-buffer pipelined receives (currently Windows IOCP and RIO) so incoming chunks are
    /// filled while earlier chunks are processed. On Linux `io_uring`, receives are currently
    /// serialized to at most 1 in-flight buffer (`in_flight` values greater than `1` are clamped
    /// to `1`) to preserve strict TCP stream ordering; readiness backends fall back to ordinary
    /// readiness reads.
    ///
    /// Use this for high-bandwidth bulk downloads on backends that support multi-buffer pipelined
    /// receives, where pinning `in_flight` receive buffers per connection (for example,
    /// `16 × 64 KiB = 1 MiB`) is justified by higher throughput.
    #[must_use]
    pub fn into_concurrent_reader(self, in_flight: usize) -> (TcpConcurrentReader, TcpWriteHalf) {
        let (r, w) = self.into_split();
        (r.into_concurrent(in_flight), w)
    }
}

impl Read for TcpStream {
    type Error = io::Error;

    async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.read().await,
            #[cfg(windows)]
            StreamInner::Rio(s) => s.read().await,
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.read().await,
            StreamInner::Readiness(s) => s.read().await,
        }
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.read_into(into).await,
            #[cfg(windows)]
            StreamInner::Rio(s) => s.read_into(into).await,
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.read_into(into).await,
            StreamInner::Readiness(s) => s.read_into(into).await,
        }
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.read_at_most_into(len, into).await,
            #[cfg(windows)]
            StreamInner::Rio(s) => s.read_at_most_into(len, into).await,
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.read_at_most_into(len, into).await,
            StreamInner::Readiness(s) => s.read_at_most_into(len, into).await,
        }
    }
}

impl Write for TcpStream {
    type Error = io::Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        Self::tx_allocator(self)
    }

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.write(data).await,
            #[cfg(windows)]
            StreamInner::Rio(s) => s.write(data).await,
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.write(data).await,
            StreamInner::Readiness(s) => s.write(data).await,
        }
    }
}

/// Read half of a split [`TcpStream`].
#[derive(Debug)]
pub struct TcpReadHalf {
    inner: ReadHalfInner,
}

impl TcpReadHalf {
    /// Converts this read half into a pipelined [`TcpConcurrentReader`].
    ///
    /// Keeps up to `in_flight` receive buffers pre-posted simultaneously on Windows IOCP and RIO
    /// for high-throughput bulk downloads; on Linux `io_uring`, serializes to at most 1 in-flight
    /// receive to preserve TCP stream ordering. See [`TcpConcurrentReader`] for platform behavior
    /// and the memory-vs-bandwidth trade-off.
    #[must_use]
    pub fn into_concurrent(self, in_flight: usize) -> TcpConcurrentReader {
        let inner = match self.inner {
            #[cfg(windows)]
            ReadHalfInner::Iocp(r) => ConcurrentReaderInner::Iocp(r.into_concurrent(in_flight, DEFAULT_READ_CHUNK_SIZE)),
            #[cfg(windows)]
            ReadHalfInner::Rio(r) => ConcurrentReaderInner::Rio(r.into_concurrent(in_flight)),
            #[cfg(target_os = "linux")]
            ReadHalfInner::IoUring(r) => ConcurrentReaderInner::IoUring(r.into_concurrent(in_flight)),
            ReadHalfInner::Readiness(r) => ConcurrentReaderInner::Readiness(r),
        };
        TcpConcurrentReader {
            inner,
            leftover: BytesView::new(),
        }
    }
}

impl Read for TcpReadHalf {
    type Error = io::Error;

    async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            ReadHalfInner::Iocp(r) => r.read().await,
            #[cfg(windows)]
            ReadHalfInner::Rio(r) => r.read().await,
            #[cfg(target_os = "linux")]
            ReadHalfInner::IoUring(r) => r.read().await,
            ReadHalfInner::Readiness(r) => r.read().await,
        }
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            ReadHalfInner::Iocp(r) => r.read_into(into).await,
            #[cfg(windows)]
            ReadHalfInner::Rio(r) => r.read_into(into).await,
            #[cfg(target_os = "linux")]
            ReadHalfInner::IoUring(r) => r.read_into(into).await,
            ReadHalfInner::Readiness(r) => r.read_into(into).await,
        }
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            ReadHalfInner::Iocp(r) => r.read_at_most_into(len, into).await,
            #[cfg(windows)]
            ReadHalfInner::Rio(r) => r.read_at_most_into(len, into).await,
            #[cfg(target_os = "linux")]
            ReadHalfInner::IoUring(r) => r.read_at_most_into(len, into).await,
            ReadHalfInner::Readiness(r) => r.read_at_most_into(len, into).await,
        }
    }
}

/// Write half of a split [`TcpStream`].
#[derive(Debug)]
pub struct TcpWriteHalf {
    inner: WriteHalfInner,
}

impl TcpWriteHalf {
    /// Returns the preferred allocator for outgoing buffers written to this half.
    #[must_use]
    pub fn tx_allocator(&self) -> BufferAllocator {
        match &self.inner {
            #[cfg(windows)]
            WriteHalfInner::Iocp(w) => w.tx_allocator(),
            #[cfg(windows)]
            WriteHalfInner::Rio(w) => w.tx_allocator(),
            #[cfg(target_os = "linux")]
            WriteHalfInner::IoUring(w) => w.tx_allocator(),
            WriteHalfInner::Readiness(_) => BufferAllocator::global(),
        }
    }

    /// Gracefully shuts down the connection asynchronously.
    ///
    /// Preferred way to finish writing and flush queued send bytes before closing.
    ///
    /// # Platform notes
    ///
    /// *Platform-specific behavior below is informational and may change in future releases.*
    ///
    /// Issues overlapped `DisconnectEx` on Windows IOCP/RIO, `IORING_OP_SHUTDOWN` on Linux
    /// `io_uring`, and `Shutdown::Write` on readiness sockets.
    pub async fn shutdown(&mut self) -> io::Result<()> {
        match &mut self.inner {
            #[cfg(windows)]
            WriteHalfInner::Iocp(w) => w.shutdown().await,
            #[cfg(windows)]
            WriteHalfInner::Rio(w) => w.shutdown().await,
            #[cfg(target_os = "linux")]
            WriteHalfInner::IoUring(w) => w.shutdown().await,
            WriteHalfInner::Readiness(w) => w.shutdown_write(),
        }
    }

    /// Synchronously shuts down the write half of the TCP connection.
    pub fn shutdown_write(&self) -> io::Result<()> {
        match &self.inner {
            #[cfg(windows)]
            WriteHalfInner::Iocp(w) => w.shutdown_write(),
            #[cfg(windows)]
            WriteHalfInner::Rio(w) => w.shutdown_write(),
            #[cfg(target_os = "linux")]
            WriteHalfInner::IoUring(w) => w.shutdown_write(),
            WriteHalfInner::Readiness(w) => w.shutdown_write(),
        }
    }
}

impl Write for TcpWriteHalf {
    type Error = io::Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        Self::tx_allocator(self)
    }

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            WriteHalfInner::Iocp(w) => w.write(data).await,
            #[cfg(windows)]
            WriteHalfInner::Rio(w) => w.write(data).await,
            #[cfg(target_os = "linux")]
            WriteHalfInner::IoUring(w) => w.write(data).await,
            WriteHalfInner::Readiness(w) => w.write(data).await,
        }
    }
}

/// Pipelined concurrent TCP reader yielding chunks in order.
///
/// Implements [`bytesbuf_io::Read`]; consume chunks with the normal [`Read::read`] method
/// (or [`Read::read_into`] / [`Read::read_at_most_into`] / [`ReadExt::read_exactly`](bytesbuf_io::ext::ReadExt::read_exactly)).
///
/// # When to use
///
/// * **Ordinary traffic (default)** — stay on [`TcpStream`] or [`TcpReadHalf`]. It posts one
///   receive at a time and pins zero receive memory while idle, which is right for RPC, HTTP,
///   and services with many connections.
/// * **High-bandwidth bulk downloads** — switch to `TcpConcurrentReader` via
///   [`TcpStream::into_concurrent_reader`] or [`TcpReadHalf::into_concurrent`]. On backends that
///   support ordered multi-buffer pipelined receives, it keeps multiple receive buffers pre-posted
///   so the OS fills upcoming chunks while your task processes the current one, trading
///   per-connection buffer RAM (`in_flight × chunk_size`) for higher streaming throughput.
///
/// # Platform notes
///
/// *Platform-specific behavior below is informational and may change in future releases.*
///
/// * **Windows (IOCP and RIO)** — keeps up to `in_flight` receives posted simultaneously (clamped
///   to the backend's outstanding-receive limit on RIO).
/// * **Linux (`io_uring`)** — currently ignores `in_flight` values greater than `1` and serializes
///   to a single in-flight receive (`max_in_flight = 1`) so independent `IORING_OP_RECV`
///   submissions cannot consume TCP stream bytes out of order across kernels.
/// * **Readiness backends (`epoll` / `kqueue`)** — falls back to ordinary readiness reads.
#[derive(Debug)]
pub struct TcpConcurrentReader {
    inner: ConcurrentReaderInner,
    leftover: BytesView,
}

impl TcpConcurrentReader {
    async fn next_chunk(&mut self) -> io::Result<BytesBuf> {
        match &mut self.inner {
            #[cfg(windows)]
            ConcurrentReaderInner::Iocp(r) => r.read_next().await,
            #[cfg(windows)]
            ConcurrentReaderInner::Rio(r) => r.read_next().await,
            #[cfg(target_os = "linux")]
            ConcurrentReaderInner::IoUring(r) => r.read_next().await,
            ConcurrentReaderInner::Readiness(r) => r.read().await,
        }
    }
}

impl Read for TcpConcurrentReader {
    type Error = io::Error;

    async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
        if !self.leftover.is_empty() {
            let mut buf = BytesBuf::new();
            buf.put_bytes(std::mem::take(&mut self.leftover));
            return Ok(buf);
        }
        self.next_chunk().await
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        if !self.leftover.is_empty() {
            let view = std::mem::take(&mut self.leftover);
            let n = view.len();
            into.put_bytes(view);
            return Ok((n, into));
        }
        let next = self.next_chunk().await?;
        let n = next.len();
        into.put_bytes(next.into_view());
        Ok((n, into))
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        if len == 0 {
            return Ok((0, into));
        }
        let mut view = if self.leftover.is_empty() {
            self.next_chunk().await?.into_view()
        } else {
            std::mem::take(&mut self.leftover)
        };
        let take = view.len().min(len);
        if take == 0 {
            return Ok((0, into));
        }
        let chunk = view.range(0..take);
        view.advance(take);
        if !view.is_empty() {
            self.leftover = view;
        }
        into.put_bytes(chunk);
        Ok((take, into))
    }
}
