// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Readiness UDP socket on `arty_mio`.

use std::alloc::Allocator;
use std::io;
use std::net::SocketAddr;

use arty::task::Context;
use arty_io_slab::RecvPool;
use arty_mio::Registered;
use bytesbuf::{BytesBuf, BytesView};
use mio::Interest;
use mio::net::UdpSocket as MioRawUdp;

use crate::{mio_context, zero_uninit_slice};

/// Async UDP socket backed by `arty_mio`.
#[derive(Debug)]
pub struct MioUdpSocket {
    registered: Registered<MioRawUdp>,
}

impl MioUdpSocket {
    /// Binds a non-blocking UDP socket on `addr` and registers it with Arty's Mio driver.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawUdp::bind(addr)?;
        let registered = context
            .register(raw, Interest::READABLE | Interest::WRITABLE)
            .map_err(io::Error::other)?;
        Ok(Self { registered })
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.registered.source().map_err(io::Error::other)?.local_addr()
    }

    /// Sends one datagram to `target`. Multi-slice views are coalesced into a
    /// contiguous datagram because UDP preserves message boundaries.
    pub async fn send_to(&mut self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        let single_slice;
        let owned;
        let payload: &[u8] = if data.slices().len() <= 1 {
            single_slice = data.first_slice();
            single_slice
        } else {
            owned = data.to_vec();
            &owned
        };

        loop {
            match self.registered.source().map_err(io::Error::other)?.send_to(payload, target) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.registered.write_ready().await.map_err(io::Error::other)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Receives one datagram directly into a caller-supplied `BytesBuf<A>`.
    pub async fn recv_from_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(usize, SocketAddr, BytesBuf<A>)> {
        let mut buf = into;
        if buf.remaining_capacity() < max_len {
            buf.reserve(max_len);
        }
        loop {
            let unfilled = buf.first_unfilled_slice();
            let cap = unfilled.len().min(max_len);
            let dst = zero_uninit_slice(&mut unfilled[..cap]);
            match self.registered.source().map_err(io::Error::other)?.recv_from(dst) {
                Ok((n, peer)) => {
                    // SAFETY: `dst[..n]` was filled by `recv_from` (and initialized above).
                    unsafe {
                        buf.advance(n);
                    }
                    return Ok((n, peer, buf));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.registered.read_ready().await.map_err(io::Error::other)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// Receives one datagram into a zero-allocation [`RecvPool`] slot and freezes it into a [`BytesView`].
    pub async fn recv_from_pool(&mut self, pool: &RecvPool) -> io::Result<(BytesView, SocketAddr)> {
        let buf = pool.acquire_buf_or_global();
        let cap = buf.remaining_capacity();
        let (_, peer, buf) = self.recv_from_into(buf, cap).await?;
        Ok((buf.into_view(), peer))
    }
}
