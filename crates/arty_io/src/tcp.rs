// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async TCP listener, stream, split halves, and pipelined
//! concurrent reader.

use std::alloc::Allocator;
use std::io;
use std::net::SocketAddr;

use arty::task::Context;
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
        let backend = crate::resolved_net_backend(self.cx)?;
        let inner = match backend {
            #[cfg(windows)]
            NetBackend::Iocp | NetBackend::Auto => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                ListenerInner::Iocp(IocpTcpListener::bind(win, addr, self.recv_pool)?)
            }
            #[cfg(windows)]
            NetBackend::Rio => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                ListenerInner::Rio(RioTcpListener::bind(win, addr)?)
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

    /// Attaches a custom [`RecvPool`] used by [`Read::read_any`].
    #[must_use]
    pub fn recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Connects asynchronously to `addr`.
    pub async fn connect(self, addr: SocketAddr) -> io::Result<TcpStream> {
        let backend = crate::resolved_net_backend(self.cx)?;
        let inner = match backend {
            #[cfg(windows)]
            NetBackend::Iocp | NetBackend::Auto => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                StreamInner::Iocp(IocpTcpStream::connect(win, addr, self.recv_pool).await?)
            }
            #[cfg(windows)]
            NetBackend::Rio => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                StreamInner::Rio(RioTcpStream::connect(win, addr).await?)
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
    /// On Windows IOCP and Winsock RIO sockets this issues overlapped `DisconnectEx`,
    /// flushing all queued send bytes before closing; on Linux `io_uring` it submits
    /// `IORING_OP_SHUTDOWN`; on readiness sockets it calls `shutdown(Shutdown::Write)`.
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
    /// Prefer [`Self::shutdown`] for Winsock RIO streams, where Windows requires
    /// overlapped `DisconnectEx` for graceful close.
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
    /// Keeps `in_flight` reads posted simultaneously in the kernel on completion backends.
    #[must_use]
    pub fn into_concurrent_reader(self, in_flight: usize) -> (TcpConcurrentReader, TcpWriteHalf) {
        let (r, w) = self.into_split();
        (r.into_concurrent(in_flight), w)
    }
}

impl Read for TcpStream {
    type Error = io::Error;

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

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.read_more_into(into).await,
            #[cfg(windows)]
            StreamInner::Rio(s) => s.read_more_into(into).await,
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.read_more_into(into).await,
            StreamInner::Readiness(s) => s.read_more_into(into).await,
        }
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            StreamInner::Iocp(s) => s.read_any().await,
            #[cfg(windows)]
            StreamInner::Rio(s) => s.read_any().await,
            #[cfg(target_os = "linux")]
            StreamInner::IoUring(s) => s.read_any().await,
            StreamInner::Readiness(s) => s.read_any().await,
        }
    }
}

impl Write for TcpStream {
    type Error = io::Error;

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
        TcpConcurrentReader { inner }
    }
}

impl Read for TcpReadHalf {
    type Error = io::Error;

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

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            ReadHalfInner::Iocp(r) => r.read_more_into(into).await,
            #[cfg(windows)]
            ReadHalfInner::Rio(r) => r.read_more_into(into).await,
            #[cfg(target_os = "linux")]
            ReadHalfInner::IoUring(r) => r.read_more_into(into).await,
            ReadHalfInner::Readiness(r) => r.read_more_into(into).await,
        }
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        match &mut self.inner {
            #[cfg(windows)]
            ReadHalfInner::Iocp(r) => r.read_any().await,
            #[cfg(windows)]
            ReadHalfInner::Rio(r) => r.read_any().await,
            #[cfg(target_os = "linux")]
            ReadHalfInner::IoUring(r) => r.read_any().await,
            ReadHalfInner::Readiness(r) => r.read_any().await,
        }
    }
}

/// Write half of a split [`TcpStream`].
#[derive(Debug)]
pub struct TcpWriteHalf {
    inner: WriteHalfInner,
}

impl TcpWriteHalf {
    /// Gracefully shuts down the connection asynchronously.
    ///
    /// Issues overlapped `DisconnectEx` on Windows IOCP/RIO, `IORING_OP_SHUTDOWN` on Linux `io_uring`,
    /// and `Shutdown::Write` on readiness sockets.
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
/// Keeps multiple receive operations posted in the kernel simultaneously on completion
/// backends (IOCP / RIO / `io_uring`) and yields chunks strictly in TCP stream order.
///
/// Implements [`bytesbuf_io::Read`] directly so it composes with `ReadExt`, `DynReader`, etc.
#[derive(Debug)]
pub struct TcpConcurrentReader {
    inner: ConcurrentReaderInner,
}

impl TcpConcurrentReader {
    /// Reads the next prefetched chunk in stream order.
    ///
    /// Returns an empty [`BytesBuf`] on EOF.
    pub async fn read_next(&mut self) -> io::Result<BytesBuf> {
        match &mut self.inner {
            #[cfg(windows)]
            ConcurrentReaderInner::Iocp(r) => r.read_next().await,
            #[cfg(windows)]
            ConcurrentReaderInner::Rio(r) => r.read_next().await,
            #[cfg(target_os = "linux")]
            ConcurrentReaderInner::IoUring(r) => r.read_next().await,
            ConcurrentReaderInner::Readiness(r) => r.read_any().await,
        }
    }
}

impl Read for TcpConcurrentReader {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        let next = self.read_next().await?;
        let view = next.into_view();
        let take = view.len().min(len);
        let chunk = view.range(0..take);
        for s in chunk.slices() {
            into.put_slice(s);
        }
        Ok((take, into))
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        let next = self.read_next().await?;
        let n = next.len();
        into.put_bytes(next.into_view());
        Ok((n, into))
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        self.read_next().await
    }
}
