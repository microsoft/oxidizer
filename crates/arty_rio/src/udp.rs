// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Winsock RIO UDP socket with **pre-posted `RIOReceiveEx`** ring AND
//! **RIO-registered `SOCKADDR_INET` slab** (required by Winsock RIO UDP so
//! incoming datagrams are never dropped and peer addresses live in registered memory).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::io;
use std::net::SocketAddr;
use std::ptr;
use std::sync::Arc;

use arty::io::ContextHandle;
use arty::task::Context;
use bytesbuf::{BytesBuf, BytesView};
use parking_lot::Mutex;
use rallocator::pinned::PinnedRegion;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IPPROTO_UDP, RIO_BUF, RIO_BUFFERID, RIO_RQ, SOCK_DGRAM, SOCKADDR, SOCKADDR_IN, SOCKADDR_INET,
    SOCKET, SOCKET_ERROR, WSA_FLAG_OVERLAPPED, WSA_FLAG_REGISTERED_IO, WSASocketW, bind, closesocket, getsockname,
};

use crate::driver::{
    RIO_INVALID_RQ, RioContext, RioOpFuture, RioOpState, RioShared, from_sockaddr_in, to_sockaddr_in,
};

const PREPOST_RECV_COUNT: usize = 8;
const ADDR_SLOT_STRIDE: usize = 64; // >= size_of::<SOCKADDR_INET>() (28 bytes), cache-line aligned!
const SEND_ADDR_SLOT: usize = PREPOST_RECV_COUNT; // dedicated registered slot for `RIOSendEx` remote addr

struct PendingUdpRecv {
    buf: BytesBuf,
    addr_slot: usize,
    fut: RioOpFuture,
}

/// Native Winsock RIO async UDP socket with pre-posted `RIOReceiveEx` ring and
/// RIO-registered `SOCKADDR_INET` slab.
pub struct RioUdpSocket {
    socket: SOCKET,
    rq: Mutex<RIO_RQ>,
    shared: Arc<RioShared>,
    _context: ContextHandle<RioContext>,
    addr_region: Arc<PinnedRegion>,
    addr_buf_id: RIO_BUFFERID,
    preposted: VecDeque<PendingUdpRecv>,
}

// SAFETY: `RIO_RQ` is synchronized under `Mutex`; `PinnedRegion` and `RioShared` are `Send + Sync`.
unsafe impl Send for RioUdpSocket {}

impl std::fmt::Debug for RioUdpSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RioUdpSocket")
            .field("socket", &self.socket)
            .field("preposted", &self.preposted.len())
            .finish_non_exhaustive()
    }
}

impl Drop for RioUdpSocket {
    fn drop(&mut self) {
        // SAFETY: Owned Winsock RIO UDP socket closed once on drop.
        unsafe {
            closesocket(self.socket);
        }
    }
}

impl RioUdpSocket {
    /// Binds a RIO UDP socket on `addr`, registers its `SOCKADDR_INET` slab,
    /// and pre-posts `RIOReceiveEx` buffers so incoming datagrams are never dropped.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = RioContext::from_task(cx)?;
        Self::bind_with_context(context, addr)
    }

    /// Binds a RIO UDP socket using an explicit [`ContextHandle<RioContext>`].
    pub fn bind_with_context(context: ContextHandle<RioContext>, addr: SocketAddr) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        // SAFETY: Creating IPv4 UDP socket with `WSA_FLAG_REGISTERED_IO | WSA_FLAG_OVERLAPPED`.
        let socket = unsafe {
            WSASocketW(
                i32::from(AF_INET),
                SOCK_DGRAM,
                IPPROTO_UDP,
                ptr::null(),
                0,
                WSA_FLAG_REGISTERED_IO | WSA_FLAG_OVERLAPPED,
            )
        };
        if socket == !0usize {
            return Err(io::Error::last_os_error());
        }
        let raw_addr = to_sockaddr_in(addr)?;
        // SAFETY: Binding fresh UDP socket to `raw_addr`.
        if unsafe {
            bind(
                socket,
                (&raw const raw_addr).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
            )
        } == SOCKET_ERROR
        {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on bind error.
            unsafe { closesocket(socket) };
            return Err(err);
        }

        let create_rq_fn = shared
            .fns
            .0
            .RIOCreateRequestQueue
            .ok_or_else(|| io::Error::other("RIOCreateRequestQueue missing"))?;
        let cq = shared.cq_handle();
        // SAFETY: Creating RIO RQ on live UDP socket with live CQ.
        let rq = unsafe { create_rq_fn(socket, 32, 1, 32, 1, cq, cq, ptr::null_mut()) };
        if rq == RIO_INVALID_RQ {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on RQ error.
            unsafe { closesocket(socket) };
            return Err(err);
        }

        // Allocate & RIO-register a dedicated 4 KiB page for `SOCKADDR_INET` buffers.
        let addr_region = Arc::new(PinnedRegion::allocate(4096)?);
        let addr_buf_id = shared.register_region_rio(&addr_region)?;

        let mut udp = Self {
            socket,
            rq: Mutex::new(rq),
            shared,
            _context: context,
            addr_region,
            addr_buf_id,
            preposted: VecDeque::with_capacity(PREPOST_RECV_COUNT),
        };
        for slot in 0..PREPOST_RECV_COUNT {
            udp.post_recv_slot(slot)?;
        }
        Ok(udp)
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        // SAFETY: `SOCKADDR_IN` is valid when zeroed.
        let mut raw: SOCKADDR_IN = unsafe { std::mem::zeroed() };
        let mut len = i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32");
        // SAFETY: Querying local address of live socket.
        if unsafe { getsockname(self.socket, (&raw mut raw).cast::<SOCKADDR>(), &raw mut len) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(from_sockaddr_in(&raw))
    }

    fn post_recv_slot(&mut self, addr_slot: usize) -> io::Result<()> {
        let mut buf = self
            .shared
            .recv_pool
            .try_acquire_buf()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "RIO pinned slab pool exhausted"))?;
        let cap = buf.remaining_capacity();
        let (data_rio, guard, locks) = self.shared.prepare_recv_buf(&mut buf, cap)?;
        let addr_rio = RIO_BUF {
            BufferId: self.addr_buf_id,
            Offset: u32::try_from(addr_slot * ADDR_SLOT_STRIDE).expect("addr offset fits u32"),
            Length: u32::try_from(size_of::<SOCKADDR_INET>()).expect("SOCKADDR_INET fits u32"),
        };
        let recv_ex = self
            .shared
            .fns
            .0
            .RIOReceiveEx
            .ok_or_else(|| io::Error::other("RIOReceiveEx missing"))?;
        let op = RioOpState::new(guard, locks);
        let ctx_ptr = Arc::into_raw(Arc::clone(&op)).cast::<c_void>().cast_mut();
        let ok = {
            let rq = self.rq.lock();
            // SAFETY: Both `data_rio` and `addr_rio` reference RIO-registered buffers pinned across completion.
            unsafe {
                recv_ex(
                    *rq,
                    &raw const data_rio,
                    1,
                    ptr::null(),
                    &raw const addr_rio,
                    ptr::null(),
                    ptr::null(),
                    0,
                    ctx_ptr,
                )
            }
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: Rejected submission; reclaim kernel Arc.
            let _reclaimed = unsafe { Arc::from_raw(ctx_ptr.cast::<RioOpState>()) };
            return Err(err);
        }
        self.preposted.push_back(PendingUdpRecv {
            buf,
            addr_slot,
            fut: RioOpFuture::new(op, Arc::clone(&self.shared)),
        });
        Ok(())
    }

    /// Receives the next pre-posted datagram zero-copy as a [`BytesView`] + peer [`SocketAddr`],
    /// and immediately re-posts a fresh `RIOReceiveEx` slot.
    pub async fn recv_from(&mut self) -> io::Result<(BytesView, SocketAddr)> {
        let Some(PendingUdpRecv { mut buf, addr_slot, fut }) = self.preposted.pop_front() else {
            return Err(io::Error::other("no pre-posted RIO UDP receive slots"));
        };
        let n = fut.await? as usize;
        // SAFETY: Kernel initialized `n` bytes in `buf` and wrote `SOCKADDR_INET` to `addr_slot`.
        unsafe {
            buf.advance(n);
        }
        let peer = {
            let base = self.addr_region.base().as_ptr();
            // SAFETY: `addr_slot * ADDR_SLOT_STRIDE` is within the 4 KiB page-aligned `addr_region` (64 B stride).
            #[expect(clippy::cast_ptr_alignment, reason = "addr_region is 4 KiB page-aligned and ADDR_SLOT_STRIDE is 64 B")]
            let addr_ptr = unsafe { base.add(addr_slot * ADDR_SLOT_STRIDE) }.cast::<SOCKADDR_INET>();
            // SAFETY: Kernel wrote a valid `SOCKADDR_INET` for IPv4 peer before completing `RIOReceiveEx`.
            let inet = unsafe { ptr::read_unaligned(addr_ptr) };
            // SAFETY: Socket is IPv4 (`AF_INET`), reading `Ipv4` variant of `SOCKADDR_INET`.
            let v4 = unsafe { inet.Ipv4 };
            from_sockaddr_in(&v4)
        };
        // Immediately replenish the pre-posted ring so no datagrams are dropped.
        self.post_recv_slot(addr_slot)?;
        Ok((buf.into_view(), peer))
    }

    /// Sends one datagram zero-copy (when `data` is a single registered unlocked slice, else shadow-copied)
    /// to `target` using `RIOSendEx` with the RIO-registered `SOCKADDR_INET` slot.
    #[expect(clippy::needless_pass_by_ref_mut, reason = "&mut self enforces exclusive access to SEND_ADDR_SLOT across await")]
    pub async fn send_to(&mut self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        let target_v4 = to_sockaddr_in(target)?;
        // SAFETY: `SOCKADDR_INET` is a plain POD WinSock union valid when zeroed.
        let mut inet: SOCKADDR_INET = unsafe { std::mem::zeroed() };
        inet.Ipv4 = target_v4;
        let addr_offset = SEND_ADDR_SLOT * ADDR_SLOT_STRIDE;
        {
            let base = self.addr_region.base().as_ptr();
            // SAFETY: `addr_offset + size_of::<SOCKADDR_INET>()` is within the 4 KiB `addr_region`.
            #[expect(clippy::cast_ptr_alignment, reason = "addr_region is 4 KiB page-aligned and ADDR_SLOT_STRIDE is 64 B")]
            let dst = unsafe { base.add(addr_offset) }.cast::<SOCKADDR_INET>();
            // SAFETY: `&mut self` grants exclusive access to `SEND_ADDR_SLOT`.
            unsafe {
                ptr::write_unaligned(dst, inet);
            }
        }
        let addr_rio = RIO_BUF {
            BufferId: self.addr_buf_id,
            Offset: u32::try_from(addr_offset).expect("addr offset fits u32"),
            Length: u32::try_from(size_of::<SOCKADDR_INET>()).expect("SOCKADDR_INET fits u32"),
        };

        // Coalesce multi-slice datagram if needed because UDP is message-framed.
        let single_view = if data.slices().len() <= 1 {
            data
        } else {
            let mut tmp = self
                .shared
                .recv_pool
                .try_acquire_buf()
                .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "RIO pinned slab pool exhausted"))?;
            for s in data.slices() {
                tmp.put_slice(s);
            }
            tmp.into_view()
        };
        let slice = single_view.first_slice();
        let (data_rio, guard, locks) = self.shared.prepare_send_slice(&single_view, slice)?;
        let send_ex = self
            .shared
            .fns
            .0
            .RIOSendEx
            .ok_or_else(|| io::Error::other("RIOSendEx missing"))?;
        let op = RioOpState::new(guard, locks);
        let ctx_ptr = Arc::into_raw(Arc::clone(&op)).cast::<c_void>().cast_mut();
        let ok = {
            let rq = self.rq.lock();
            // SAFETY: `data_rio` and `addr_rio` reference valid RIO-registered buffers; `&mut self` keeps `addr_rio` exclusive until `.await`.
            unsafe {
                send_ex(
                    *rq,
                    &raw const data_rio,
                    1,
                    ptr::null(),
                    &raw const addr_rio,
                    ptr::null(),
                    ptr::null(),
                    0,
                    ctx_ptr,
                )
            }
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: Rejected submission; reclaim kernel Arc.
            let _reclaimed = unsafe { Arc::from_raw(ctx_ptr.cast::<RioOpState>()) };
            return Err(err);
        }
        let n = RioOpFuture::new(op, Arc::clone(&self.shared)).await? as usize;
        Ok(n)
    }
}
