// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async UDP socket.

use std::alloc::Allocator;
use std::io;
use std::net::SocketAddr;

use arty::task::Context;
use bytesbuf::{BytesBuf, BytesView};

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
    Readiness(MioUdpSocket),
}

/// Unified async UDP socket.
#[derive(Debug)]
pub struct UdpSocket {
    inner: UdpInner,
}

/// Builder for configuring a [`UdpSocket`].
///
/// Allows explicit backend overrides and attaching a custom [`RecvPool`].
#[derive(Debug)]
pub struct UdpSocketBuilder<'a> {
    cx: &'a Context,
    backend: NetBackend,
    recv_pool: Option<RecvPool>,
}

impl UdpSocketBuilder<'_> {
    /// Selects a specific [`NetBackend`] for this UDP socket.
    #[must_use]
    pub const fn backend(mut self, backend: NetBackend) -> Self {
        self.backend = backend;
        self
    }

    /// Attaches a custom [`RecvPool`] for [`UdpSocket::recv_from`].
    #[must_use]
    pub fn recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Binds the UDP socket on `addr`.
    pub fn bind(self, addr: SocketAddr) -> io::Result<UdpSocket> {
        let backend = if self.backend == NetBackend::Auto {
            crate::config::active_backends(self.cx)?.net
        } else {
            self.backend
        };
        let inner = match backend {
            #[cfg(windows)]
            NetBackend::Iocp | NetBackend::Auto => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                UdpInner::Iocp(IocpUdpSocket::bind(win, addr, self.recv_pool)?)
            }
            #[cfg(windows)]
            NetBackend::Rio => {
                let win = crate::arch::windows::windows_context(self.cx)?;
                UdpInner::Rio(RioUdpSocket::bind(win, addr)?)
            }
            NetBackend::Readiness => UdpInner::Readiness(MioUdpSocket::bind(self.cx, addr, self.recv_pool)?),
            #[cfg(target_os = "linux")]
            NetBackend::IoUring => UdpInner::Readiness(MioUdpSocket::bind(self.cx, addr, self.recv_pool)?),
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
        UdpSocketBuilder {
            cx,
            backend: NetBackend::Auto,
            recv_pool: None,
        }
    }

    /// Returns the concrete [`NetBackend`] backing this UDP socket.
    #[must_use]
    pub const fn backend(&self) -> NetBackend {
        match &self.inner {
            #[cfg(windows)]
            UdpInner::Iocp(_) => NetBackend::Iocp,
            #[cfg(windows)]
            UdpInner::Rio(_) => NetBackend::Rio,
            UdpInner::Readiness(_) => NetBackend::Readiness,
        }
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            #[cfg(windows)]
            UdpInner::Iocp(u) => u.local_addr(),
            #[cfg(windows)]
            UdpInner::Rio(u) => u.local_addr(),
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
            UdpInner::Readiness(u) => u.send_to(data, target).await,
        }
    }

    /// Receives one datagram into a pooled [`BytesView`].
    ///
    /// Returns `(payload, peer_addr)` backed by a zero-allocation receive pool slot.
    pub async fn recv_from(&mut self) -> io::Result<(BytesView, SocketAddr)> {
        match &mut self.inner {
            #[cfg(windows)]
            UdpInner::Iocp(u) => u.recv_from().await,
            #[cfg(windows)]
            UdpInner::Rio(u) => u.recv_from().await,
            UdpInner::Readiness(u) => u.recv_from().await,
        }
    }

    /// Receives one datagram directly into `into`.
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
            UdpInner::Readiness(u) => u.recv_from_into(into, max_len).await,
        }
    }
}
