// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async UDP socket.

use std::alloc::Allocator;
use std::io;
use std::net::SocketAddr;

use arty::task::Context;
use bytesbuf::alloc::BufferAllocator;
use bytesbuf::{BytesBuf, BytesView};

#[cfg(target_os = "linux")]
use crate::arch::linux::uring::UringUdpSocket;
use crate::arch::mio_readiness::MioUdpSocket;
#[cfg(windows)]
use crate::arch::windows::iocp::IocpUdpSocket;
#[cfg(windows)]
use crate::arch::windows::rio::RioUdpSocket;
use crate::config_impl::NetBackend;
use crate::slab::RecvPool;

#[derive(Debug)]
enum UdpInner {
    #[cfg(windows)]
    Iocp(IocpUdpSocket),
    #[cfg(windows)]
    Rio(RioUdpSocket),
    #[cfg(target_os = "linux")]
    IoUring(UringUdpSocket),
    Readiness(MioUdpSocket),
}

/// Unified async UDP socket.
///
/// # Choosing a receive method
///
/// * **[`recv_from`](Self::recv_from) *(preferred default)*** — receives one datagram into a
///   runtime-managed pooled buffer without per-packet allocation.
/// * **[`recv_from_into`](Self::recv_from_into)** — receives one datagram directly into a
///   caller-supplied [`BytesBuf`] (use when appending into an existing buffer or targeting a
///   custom [`Allocator`]).
#[derive(Debug)]
pub struct UdpSocket {
    inner: UdpInner,
}

/// Builder for configuring a [`UdpSocket`].
#[derive(Debug)]
pub struct UdpSocketBuilder<'a> {
    cx: &'a Context,
    recv_pool: Option<RecvPool>,
}

impl UdpSocketBuilder<'_> {
    /// Attaches a custom [`RecvPool`] for [`UdpSocket::recv_from`].
    #[must_use]
    pub fn recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Binds the UDP socket on `addr`.
    pub fn bind(self, addr: SocketAddr) -> io::Result<UdpSocket> {
        let backend = crate::resolved_net_backend_for_addr(self.cx, addr)?;
        let inner = match backend {
            #[cfg(windows)]
            NetBackend::Iocp | NetBackend::Auto => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                UdpInner::Iocp(IocpUdpSocket::bind(win, addr, self.recv_pool)?)
            }
            #[cfg(windows)]
            NetBackend::Rio => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                UdpInner::Rio(RioUdpSocket::bind(win, addr, self.recv_pool)?)
            }
            NetBackend::Readiness => UdpInner::Readiness(MioUdpSocket::bind(self.cx, addr, self.recv_pool)?),
            #[cfg(target_os = "linux")]
            NetBackend::IoUring => {
                let lin = crate::arch::linux::linux_context(self.cx)?;
                UdpInner::IoUring(UringUdpSocket::bind(lin.uring()?, addr, self.recv_pool)?)
            }
            #[cfg(not(windows))]
            NetBackend::Auto => UdpInner::Readiness(MioUdpSocket::bind(self.cx, addr, self.recv_pool)?),
        };
        Ok(UdpSocket { inner })
    }
}

impl UdpSocket {
    /// Binds a UDP socket on `addr` with the default backend.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        Self::builder(cx).bind(addr)
    }

    /// Starts building a [`UdpSocket`] with custom options.
    #[must_use]
    pub const fn builder(cx: &Context) -> UdpSocketBuilder<'_> {
        UdpSocketBuilder { cx, recv_pool: None }
    }

    /// Returns the preferred allocator for outgoing datagrams written to this socket.
    ///
    /// Returns a slab-backed [`BufferAllocator`] carrying the worker TX pool's slot size
    /// as [`preferred_block_size`](BufferAllocator::preferred_block_size) on registered
    /// backends (Winsock RIO, Linux `io_uring`), and [`BufferAllocator::global()`] on
    /// IOCP and Readiness backends.
    #[must_use]
    pub fn tx_allocator(&self) -> BufferAllocator {
        match &self.inner {
            #[cfg(windows)]
            UdpInner::Rio(u) => u.tx_allocator(),
            #[cfg(target_os = "linux")]
            UdpInner::IoUring(u) => u.tx_allocator(),
            #[cfg(windows)]
            UdpInner::Iocp(_) => BufferAllocator::global(),
            UdpInner::Readiness(_) => BufferAllocator::global(),
        }
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            #[cfg(windows)]
            UdpInner::Iocp(u) => u.local_addr(),
            #[cfg(windows)]
            UdpInner::Rio(u) => u.local_addr(),
            #[cfg(target_os = "linux")]
            UdpInner::IoUring(u) => u.local_addr(),
            UdpInner::Readiness(u) => u.local_addr(),
        }
    }

    /// Sends one datagram to `target`.
    pub async fn send_to(&mut self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        match &mut self.inner {
            #[cfg(windows)]
            UdpInner::Iocp(u) => u.send_to(data, target).await,
            #[cfg(windows)]
            UdpInner::Rio(u) => u.send_to(data, target).await,
            #[cfg(target_os = "linux")]
            UdpInner::IoUring(u) => u.send_to(data, target).await,
            UdpInner::Readiness(u) => u.send_to(data, target).await,
        }
    }

    /// Receives one datagram into a pooled [`BytesView`].
    ///
    /// Preferred default for receiving datagrams: returns `(payload, peer_addr)` backed by a
    /// runtime-managed receive pool slot.
    pub async fn recv_from(&mut self) -> io::Result<(BytesView, SocketAddr)> {
        match &mut self.inner {
            #[cfg(windows)]
            UdpInner::Iocp(u) => u.recv_from().await,
            #[cfg(windows)]
            UdpInner::Rio(u) => u.recv_from().await,
            #[cfg(target_os = "linux")]
            UdpInner::IoUring(u) => u.recv_from().await,
            UdpInner::Readiness(u) => u.recv_from().await,
        }
    }

    /// Receives one datagram directly into `into`.
    ///
    /// Use when appending into an existing [`BytesBuf`] or reading into a custom [`Allocator`].
    pub async fn recv_from_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(usize, SocketAddr, BytesBuf<A>)> {
        match &mut self.inner {
            #[cfg(windows)]
            UdpInner::Iocp(u) => u.recv_from_into(into, max_len).await,
            #[cfg(windows)]
            UdpInner::Rio(u) => u.recv_from_into(into, max_len).await,
            #[cfg(target_os = "linux")]
            UdpInner::IoUring(u) => u.recv_from_into(into, max_len).await,
            UdpInner::Readiness(u) => u.recv_from_into(into, max_len).await,
        }
    }
}
