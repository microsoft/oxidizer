// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Winsock RIO TCP (`RioTcpListener`, `RioTcpStream`, `RioConcurrentReader`)
//! and pre-posted RIO UDP (`RioUdpSocket`) multiplexed onto the unified
//! [`WindowsIoContext`] IOCP port and shared [`PinnedSlabPool`](crate::slab::PinnedSlabPool).

use std::alloc::Allocator;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::ptr::{self, NonNull};
use std::sync::Arc;

use arty::io::ContextHandle;
use bytesbuf::{BytesBuf, BytesView};
use parking_lot::Mutex;
use smallvec::SmallVec;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IPPROTO_TCP, IPPROTO_UDP, LPFN_ACCEPTEX, LPFN_CONNECTEX, RIO_BUF, RIO_BUFFERID, RIO_MSG_DEFER, RIO_RQ,
    SO_UPDATE_ACCEPT_CONTEXT, SO_UPDATE_CONNECT_CONTEXT, SOCK_DGRAM, SOCK_STREAM, SOCKADDR, SOCKADDR_IN, SOCKADDR_INET, SOCKET,
    SOCKET_ERROR, SOL_SOCKET, WSA_FLAG_OVERLAPPED, WSA_FLAG_REGISTERED_IO, WSAGetLastError, WSASocketW, bind, closesocket, listen,
    setsockopt,
};

use super::iocp::{socket_local_addr, socket_peer_addr, socket_set_linger_zero, socket_set_nodelay, socket_shutdown_write};
use super::{
    OpState, PreparedRioOp, RIO_INVALID_RQ, RioBorrowOpFuture, RioEngine, RioExtraGuard, RioOpFuture, RioOpState, RioRegisteredPool,
    SocketGuard, WindowsIoContext, finish_submit, from_sockaddr_in, load_accept_ex, load_connect_ex, to_sockaddr_in,
};
use crate::slab::{PinnedRegion, PinnedSlabPool};

#[expect(clippy::cast_possible_truncation, reason = "SOCKADDR_IN + 16 is 32 bytes")]
const ACCEPT_ADDR_SLOT: u32 = (size_of::<SOCKADDR_IN>() + 16) as u32;
const MAX_OUTSTANDING_RECV: u32 = 64;
const MAX_OUTSTANDING_SEND: u32 = 64;

const UDP_PREPOST_RECV_COUNT: usize = 8;
/// Default socket-owned receive pool capacity (8 pre-posted + 8 caller headroom slots) so
/// unrelated idle UDP sockets never consume or exhaust the shared worker RX pool.
const UDP_SOCKET_POOL_SLOTS: usize = UDP_PREPOST_RECV_COUNT * 2;
const UDP_ADDR_SLOT_STRIDE: usize = 64;
const UDP_SEND_ADDR_BASE: usize = UDP_PREPOST_RECV_COUNT;
const UDP_SEND_ADDR_COUNT: usize = 32;

struct RioSocketInner {
    socket: SOCKET,
    rq: Mutex<RIO_RQ>,
    rio: Arc<RioEngine>,
    recv_pool: crate::slab::RecvPool,
    custom_reg: Option<Arc<RioRegisteredPool>>,
    _context: Option<ContextHandle<WindowsIoContext>>,
}

// SAFETY: `RIO_RQ` is synchronized under `Mutex`; `RioEngine` is `Send + Sync`.
unsafe impl Send for RioSocketInner {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for RioSocketInner {}

impl std::fmt::Debug for RioSocketInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RioSocketInner")
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

impl Drop for RioSocketInner {
    fn drop(&mut self) {
        if self.socket != !0usize {
            // SAFETY: Owned Winsock RIO socket closed once on final handle drop.
            unsafe {
                closesocket(self.socket);
            }
        }
    }
}

fn create_rio_tcp_socket() -> io::Result<SOCKET> {
    // SAFETY: Creating IPv4 TCP socket with `WSA_FLAG_REGISTERED_IO | WSA_FLAG_OVERLAPPED`.
    let s = unsafe {
        WSASocketW(
            i32::from(AF_INET),
            SOCK_STREAM,
            IPPROTO_TCP,
            ptr::null(),
            0,
            WSA_FLAG_REGISTERED_IO | WSA_FLAG_OVERLAPPED,
        )
    };
    if s == !0usize {
        return Err(io::Error::last_os_error());
    }
    Ok(s)
}

fn create_rq(rio: &RioEngine, socket: SOCKET) -> io::Result<RIO_RQ> {
    let create_fn = rio
        .fns
        .0
        .RIOCreateRequestQueue
        .ok_or_else(|| io::Error::other("RIOCreateRequestQueue missing"))?;
    let cq = rio.cq_handle();
    // SAFETY: Live RIO socket and live `RIO_CQ` owned by `rio`.
    let rq = unsafe { create_fn(socket, MAX_OUTSTANDING_RECV, 1, MAX_OUTSTANDING_SEND, 1, cq, cq, ptr::null_mut()) };
    if rq == RIO_INVALID_RQ {
        return Err(io::Error::last_os_error());
    }
    Ok(rq)
}

#[derive(Debug)]
pub(crate) struct RioTcpListener {
    socket: SOCKET,
    accept_ex: LPFN_ACCEPTEX,
    context: ContextHandle<WindowsIoContext>,
    rio: Arc<RioEngine>,
    recv_pool: crate::slab::RecvPool,
    custom_reg: Option<Arc<RioRegisteredPool>>,
}

impl Drop for RioTcpListener {
    fn drop(&mut self) {
        // SAFETY: Listener owns its socket exclusively.
        unsafe {
            closesocket(self.socket);
        }
    }
}

impl RioTcpListener {
    pub(crate) fn bind(
        context: ContextHandle<WindowsIoContext>,
        addr: SocketAddr,
        recv_pool: Option<crate::slab::RecvPool>,
    ) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let rio = shared.rio()?;
        let (recv_pool, custom_reg) = match recv_pool {
            Some(pool) => {
                let (_, reg) = rio.acquire_pool_registration(pool.pool())?;
                (pool, reg)
            }
            None => (rio.recv_pool.clone(), None),
        };
        let raw_addr = to_sockaddr_in(addr)?;
        let socket = create_rio_tcp_socket()?;
        // SAFETY: Binding fresh RIO listener socket to `raw_addr`.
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
        // SAFETY: Listening with backlog 1024.
        if unsafe { listen(socket, 1024) } == SOCKET_ERROR {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on listen error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        let accept_ex = match load_accept_ex(socket) {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: Cleanup on WSAIoctl error.
                unsafe { closesocket(socket) };
                return Err(e);
            }
        };
        if let Err(err) = shared.associate(socket as HANDLE) {
            // SAFETY: Cleanup on IOCP associate error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        Ok(Self {
            socket,
            accept_ex,
            context,
            rio,
            recv_pool,
            custom_reg,
        })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.socket)
    }

    pub(crate) async fn accept(&mut self) -> io::Result<(RioTcpStream, SocketAddr)> {
        let accept_fn = self
            .accept_ex
            .ok_or_else(|| io::Error::other("AcceptEx function pointer unavailable"))?;
        let client_sock = SocketGuard::new(create_rio_tcp_socket()?);
        let fut = {
            let mut addr_buf = BytesBuf::with_capacity((ACCEPT_ADDR_SLOT as usize) * 2);
            let addr_ptr = addr_buf.first_unfilled_slice().as_mut_ptr().cast::<u8>();
            self.rio.try_begin_op()?;
            let op = OpState::acquire(0);
            let ov = OpState::overlapped_ptr(op);
            let mut received: u32 = 0;
            // SAFETY: `addr_ptr` has `2 * ACCEPT_ADDR_SLOT` bytes pinned by stack borrow (and `guard_fn` if async).
            let ok = unsafe {
                accept_fn(
                    self.socket,
                    client_sock.raw(),
                    addr_ptr.cast(),
                    0,
                    ACCEPT_ADDR_SLOT,
                    ACCEPT_ADDR_SLOT,
                    &raw mut received,
                    ov,
                )
            };
            let err = if ok != 0 {
                0
            } else {
                // SAFETY: Reading Winsock error immediately after `AcceptEx`.
                unsafe { WSAGetLastError() }
            };
            finish_submit(&self.rio.submit_state, self.socket as HANDLE, op, ok != 0, received, err, || {
                Some(addr_buf.extend_lifetime())
            })
        };
        let _ = fut.await?;

        let listen_sock = self.socket;
        // SAFETY: Standard `SO_UPDATE_ACCEPT_CONTEXT`.
        if unsafe {
            setsockopt(
                client_sock.raw(),
                SOL_SOCKET,
                SO_UPDATE_ACCEPT_CONTEXT,
                (&raw const listen_sock).cast::<u8>(),
                i32::try_from(size_of::<SOCKET>()).expect("SOCKET size fits i32"),
            )
        } == SOCKET_ERROR
        {
            return Err(io::Error::last_os_error());
        }

        let peer = socket_peer_addr(client_sock.raw())?;
        let shared = self.context.shared()?;
        shared.associate(client_sock.raw() as HANDLE)?;
        let rq = create_rq(&self.rio, client_sock.raw())?;
        Ok((
            RioTcpStream {
                inner: Arc::new(RioSocketInner {
                    socket: client_sock.into_raw(),
                    rq: Mutex::new(rq),
                    rio: Arc::clone(&self.rio),
                    recv_pool: self.recv_pool.clone(),
                    custom_reg: self.custom_reg.clone(),
                    _context: Some(self.context.clone()),
                }),
            },
            peer,
        ))
    }
}

#[derive(Debug)]
pub(crate) struct RioTcpStream {
    inner: Arc<RioSocketInner>,
}

#[derive(Debug)]
pub(crate) struct RioTcpReadHalf {
    inner: Arc<RioSocketInner>,
}

#[derive(Debug)]
pub(crate) struct RioTcpWriteHalf {
    inner: Arc<RioSocketInner>,
}

impl RioTcpStream {
    pub(crate) async fn connect(
        context: ContextHandle<WindowsIoContext>,
        addr: SocketAddr,
        recv_pool: Option<crate::slab::RecvPool>,
    ) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let rio = shared.rio()?;
        let (recv_pool, custom_reg) = match recv_pool {
            Some(pool) => {
                let (_, reg) = rio.acquire_pool_registration(pool.pool())?;
                (pool, reg)
            }
            None => (rio.recv_pool.clone(), None),
        };
        let socket = SocketGuard::new(create_rio_tcp_socket()?);
        let local_any = to_sockaddr_in(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))?;
        // SAFETY: Binding socket to `0.0.0.0:0` before `ConnectEx`.
        if unsafe {
            bind(
                socket.raw(),
                (&raw const local_any).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
            )
        } == SOCKET_ERROR
        {
            return Err(io::Error::last_os_error());
        }
        let connect_ex: LPFN_CONNECTEX = load_connect_ex(socket.raw())?;
        shared.associate(socket.raw() as HANDLE)?;
        let connect_fn = connect_ex.ok_or_else(|| io::Error::other("ConnectEx function pointer unavailable"))?;
        let remote = to_sockaddr_in(addr)?;
        let fut = {
            shared.try_begin_op()?;
            let op = OpState::acquire(0);
            let ov = OpState::overlapped_ptr(op);
            let mut sent: u32 = 0;
            // SAFETY: Valid `SOCKADDR_IN` and IOCP-associated socket for `ConnectEx`.
            let ok = unsafe {
                connect_fn(
                    socket.raw(),
                    (&raw const remote).cast::<SOCKADDR>(),
                    i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
                    ptr::null(),
                    0,
                    &raw mut sent,
                    ov,
                )
            };
            let err = if ok != 0 {
                0
            } else {
                // SAFETY: Reading Winsock error immediately after `ConnectEx`.
                unsafe { WSAGetLastError() }
            };
            finish_submit(&shared.submit_state, socket.raw() as HANDLE, op, ok != 0, sent, err, || None)
        };
        let _ = fut.await?;
        // SAFETY: Standard `SO_UPDATE_CONNECT_CONTEXT`.
        if unsafe { setsockopt(socket.raw(), SOL_SOCKET, SO_UPDATE_CONNECT_CONTEXT, ptr::null(), 0) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        let rq = create_rq(&rio, socket.raw())?;
        Ok(Self {
            inner: Arc::new(RioSocketInner {
                socket: socket.into_raw(),
                rq: Mutex::new(rq),
                rio,
                recv_pool,
                custom_reg,
                _context: Some(context),
            }),
        })
    }

    pub(crate) fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        socket_set_nodelay(self.inner.socket, nodelay)
    }

    pub(crate) fn set_linger_zero(&self) -> io::Result<()> {
        socket_set_linger_zero(self.inner.socket)
    }

    pub(crate) fn peer_addr(&self) -> io::Result<SocketAddr> {
        socket_peer_addr(self.inner.socket)
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.inner.socket)
    }

    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        socket_shutdown_write(self.inner.socket)
    }

    pub(crate) async fn shutdown(&self) -> io::Result<()> {
        super::disconnect_ex_socket(&self.inner.rio.submit_state, self.inner.socket).await
    }

    pub(crate) fn into_split(self) -> (RioTcpReadHalf, RioTcpWriteHalf) {
        (
            RioTcpReadHalf {
                inner: Arc::clone(&self.inner),
            },
            RioTcpWriteHalf { inner: self.inner },
        )
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(&self.inner, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(&self.inner, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        read_any_impl(&self.inner).await
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.inner.rio.tx_allocator()
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(&self.inner, data).await
    }
}

impl RioTcpReadHalf {
    pub(crate) fn into_concurrent(self, in_flight: usize) -> RioConcurrentReader {
        let depth = in_flight.clamp(1, MAX_OUTSTANDING_RECV as usize);
        RioConcurrentReader {
            inner: self.inner,
            target_in_flight: depth,
            pending: VecDeque::with_capacity(depth),
            eof: false,
        }
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(&self.inner, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(&self.inner, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        read_any_impl(&self.inner).await
    }
}

impl RioTcpWriteHalf {
    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        socket_shutdown_write(self.inner.socket)
    }

    pub(crate) async fn shutdown(&self) -> io::Result<()> {
        super::disconnect_ex_socket(&self.inner.rio.submit_state, self.inner.socket).await
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.inner.rio.tx_allocator()
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(&self.inner, data).await
    }
}

struct QueuedRioOp(Option<NonNull<RioOpState>>);

// SAFETY: `RioOpState` is synchronized via atomic `state` + `refs`.
unsafe impl Send for QueuedRioOp {}

impl Drop for QueuedRioOp {
    fn drop(&mut self) {
        if let Some(op) = self.0.take() {
            // SAFETY: Each queued entry holds one caller ref; kernel retains its ref + `MemoryGuard` until completion.
            unsafe {
                RioOpState::release(op);
            }
        }
    }
}

/// Copies initialized bytes out of a kernel-only `private_rx_staging_pool` slot into an
/// owned `Global` [`BytesBuf`] and drops the staging slot immediately so callers can never
/// retain or exhaust kernel-private staging capacity.
fn copy_out_private_staging(buf: BytesBuf) -> BytesBuf {
    let view = buf.into_view();
    let mut owned = BytesBuf::with_capacity(view.len());
    for s in view.slices() {
        owned.put_slice(s);
    }
    drop(view);
    owned
}

struct PendingRioRecv {
    buf: BytesBuf,
    op: QueuedRioOp,
    /// When `true`, `buf` came from `RioEngine::private_rx_staging_pool` (kernel-only) and
    /// must be copied out to an owned `Global` buffer on completion so the staging slot is
    /// never exposed to callers.
    private_staging: bool,
}

pub(crate) struct RioConcurrentReader {
    inner: Arc<RioSocketInner>,
    target_in_flight: usize,
    pending: VecDeque<PendingRioRecv>,
    eof: bool,
}

impl std::fmt::Debug for RioConcurrentReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RioConcurrentReader")
            .field("target_in_flight", &self.target_in_flight)
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl RioConcurrentReader {
    fn refill(&mut self) -> io::Result<()> {
        if self.eof {
            return Ok(());
        }
        // Low-watermark batching: wait until half the receive queue has drained before
        // refilling so `RIO_MSG_DEFER` amortizes `rq.lock()` and kernel doorbells across
        // `target_in_flight / 2` receives instead of refilling 1-by-1.
        let low_watermark = (self.target_in_flight / 2).max(1);
        if !self.pending.is_empty() && self.pending.len() > low_watermark {
            return Ok(());
        }
        let needed = self.target_in_flight.saturating_sub(self.pending.len());
        if needed == 0 {
            return Ok(());
        }
        let recv_fn = self
            .inner
            .rio
            .fns
            .0
            .RIOReceive
            .ok_or_else(|| io::Error::other("RIOReceive missing"))?;

        // Prepare batch of freshly popped exclusive buffers before acquiring `rq.lock()` once.
        let mut prepared: SmallVec<[(BytesBuf, RIO_BUF, NonNull<RioOpState>); 16]> = SmallVec::new();
        for _ in 0..needed {
            let Some(mut buf) = self.inner.recv_pool.try_acquire_buf() else {
                break;
            };
            let (ptr, cap) = {
                let unfilled = buf.first_unfilled_slice();
                (unfilled.as_ptr().cast::<u8>(), unfilled.len())
            };
            let (rio_buf, extra) = match self.inner.rio.rio_buf_for_rx_slot(ptr, cap, self.inner.custom_reg.as_ref()) {
                Ok(v) => v,
                Err(err) => {
                    for (_, _, op) in prepared {
                        // SAFETY: Never submitted to kernel; sole owner recycles `op`.
                        unsafe {
                            RioOpState::recycle_sole_owner(op);
                        }
                    }
                    return Err(err);
                }
            };
            // Freshly popped from `recv_pool` exclusively for this op; skip redundant atomic slot lock.
            let op = RioOpState::acquire_with_extra(buf.extend_lifetime(), crate::slab::BorrowedLocks::Empty, extra);
            prepared.push((buf, rio_buf, op));
        }
        let count = prepared.len();
        if count == 0 {
            return Ok(());
        }

        // Submit the entire refill batch under one `rq.lock()`, deferring kernel doorbell
        // via `RIO_MSG_DEFER` until the final receive in the batch.
        let rq = self.inner.rq.lock();
        let mut submitted_count = 0usize;
        let mut submit_err = None;
        let mut iter = prepared.into_iter().enumerate();
        for (idx, (buf, rio_buf, op)) in &mut iter {
            if let Err(err) = self.inner.rio.try_begin_op() {
                // SAFETY: Driver shut down before submission; sole owner recycles `op`.
                unsafe {
                    RioOpState::recycle_sole_owner(op);
                }
                submit_err = Some(err);
                break;
            }
            let flags = if idx + 1 < count { RIO_MSG_DEFER } else { 0 };
            let ctx_ptr = op.as_ptr().cast::<c_void>();
            // SAFETY: `rio_buf` references an exclusively owned registered slot pinned by `op`.
            let ok = unsafe { recv_fn(*rq, &raw const rio_buf, 1, flags, ctx_ptr) };
            if ok == 0 {
                let err = io::Error::last_os_error();
                // SAFETY: Submission rejected; sole owner recycles `op`.
                unsafe {
                    RioOpState::recycle_sole_owner(op);
                }
                self.inner.rio.end_op();
                submit_err = Some(err);
                break;
            }
            submitted_count += 1;
            self.pending.push_back(PendingRioRecv {
                buf,
                op: QueuedRioOp(Some(op)),
                private_staging: false,
            });
        }
        // Recycle any remaining prepared ops after an early submission error.
        for (_, (_, _, op)) in iter {
            // SAFETY: Never submitted to kernel; sole owner recycles `op`.
            unsafe {
                RioOpState::recycle_sole_owner(op);
            }
        }
        // If we already deferred earlier ops before a later op failed, flush the deferred ones.
        if submit_err.is_some() && submitted_count > 0 {
            // SAFETY: Zero-buffer commit flushes previously deferred `RIOReceive` calls on `*rq`.
            let _ = unsafe { recv_fn(*rq, ptr::null(), 0, 0, ptr::null_mut()) };
        }
        drop(rq);

        if let Some(err) = submit_err
            && self.pending.is_empty()
        {
            return Err(err);
        }
        Ok(())
    }

    pub(crate) async fn read_next(&mut self) -> io::Result<BytesBuf> {
        if self.eof {
            return Ok(BytesBuf::new());
        }
        self.refill()?;
        if self.pending.is_empty() {
            // All RX slots were temporarily held by downstream consumers (for example
            // `ReadExt::read_exactly(slot_size + 1)` on a 1-slot RX pool). Fall back to
            // kernel-private RX staging (preferring `recv_pool` if a slot just became free)
            // and enqueue the posted receive so canceling this future never discards
            // in-flight stream bytes.
            let (mut buf, private_staging) = self.inner.rio.acquire_rx_staging_buf_with_origin_async(&self.inner.recv_pool).await;
            let (ptr, cap) = {
                let unfilled = buf.first_unfilled_slice();
                (unfilled.as_ptr().cast::<u8>(), unfilled.len())
            };
            let (rio_buf, extra) = self.inner.rio.rio_buf_for_rx_slot(ptr, cap, self.inner.custom_reg.as_ref())?;
            let recv_fn = self
                .inner
                .rio
                .fns
                .0
                .RIOReceive
                .ok_or_else(|| io::Error::other("RIOReceive missing"))?;
            self.inner.rio.try_begin_op()?;
            let op = RioOpState::acquire_with_extra(buf.extend_lifetime(), crate::slab::BorrowedLocks::Empty, extra);
            let ctx_ptr = op.as_ptr().cast::<c_void>();
            let ok = {
                let rq = self.inner.rq.lock();
                // SAFETY: `rio_buf` references an exclusively owned registered slot pinned by `op`.
                unsafe { recv_fn(*rq, &raw const rio_buf, 1, 0, ctx_ptr) }
            };
            if ok == 0 {
                let err = io::Error::last_os_error();
                // SAFETY: Submission rejected; sole owner recycles `op`.
                unsafe {
                    RioOpState::recycle_sole_owner(op);
                }
                self.inner.rio.end_op();
                return Err(err);
            }
            self.pending.push_back(PendingRioRecv {
                buf,
                op: QueuedRioOp(Some(op)),
                private_staging,
            });
        }
        // Poll the front entry IN PLACE so canceling or dropping this future leaves the
        // in-flight `RIOReceive` and its buffer intact at the head of `self.pending`.
        let res = std::future::poll_fn(|cx| {
            let front = self.pending.front_mut().expect("pending ensured non-empty above");
            super::poll_rio_op_slot(&mut front.op.0, &self.inner.rio, cx)
        })
        .await;
        // Remove the front entry immediately after completion (Ok or Err) so a consumed
        // operation is never polled again.
        let PendingRioRecv {
            mut buf, private_staging, ..
        } = self.pending.pop_front().expect("front checked Some above");
        let n = res? as usize;
        if n == 0 {
            self.eof = true;
            self.pending.clear();
            return Ok(BytesBuf::new());
        }
        // SAFETY: Kernel initialized `n` bytes in `buf`.
        unsafe {
            buf.advance(n);
        }
        if private_staging {
            // Release the kernel-private staging slot immediately before returning or refilling.
            buf = copy_out_private_staging(buf);
        }
        let _ = self.refill();
        Ok(buf)
    }
}

fn submit_rio_recv_buf<'a, A: Allocator + Clone + Send + 'static>(
    inner: &'a RioSocketInner,
    buf: &mut BytesBuf<A>,
    max_len: usize,
) -> io::Result<Option<RioBorrowOpFuture<'a>>> {
    inner.rio.try_begin_op()?;
    let Some(prepared) = inner
        .rio
        .prepare_recv_buf(buf, max_len, inner.recv_pool.pool(), inner.custom_reg.as_ref())
    else {
        inner.rio.end_op();
        return Ok(None);
    };
    let Some(recv_fn) = inner.rio.fns.0.RIOReceive else {
        inner.rio.end_op();
        return Err(io::Error::other("RIOReceive missing"));
    };
    let rio_buf = prepared.rio_buf;
    let op = RioOpState::acquire_prepared(prepared);
    let ctx_ptr = op.as_ptr().cast::<c_void>();
    let ok = {
        let rq = inner.rq.lock();
        // SAFETY: `rio_buf` references a registered, exclusively locked slot pinned by `op`.
        unsafe { recv_fn(*rq, &raw const rio_buf, 1, 0, ctx_ptr) }
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        // SAFETY: Submission rejected; sole owner recycles `op`.
        unsafe {
            RioOpState::recycle_sole_owner(op);
        }
        inner.rio.end_op();
        return Err(err);
    }
    Ok(Some(RioBorrowOpFuture::new(op, &inner.rio)))
}

fn submit_rio_recv_exclusive_slot<'a>(inner: &'a RioSocketInner, buf: &mut BytesBuf, max_len: usize) -> io::Result<RioBorrowOpFuture<'a>> {
    let (ptr, cap) = {
        let unfilled = buf.first_unfilled_slice();
        (unfilled.as_ptr().cast::<u8>(), unfilled.len().min(max_len))
    };
    let (rio_buf, extra) = inner.rio.rio_buf_for_rx_slot(ptr, cap, inner.custom_reg.as_ref())?;
    let recv_fn = inner.rio.fns.0.RIOReceive.ok_or_else(|| io::Error::other("RIOReceive missing"))?;
    inner.rio.try_begin_op()?;
    // Freshly popped from `recv_pool` or `private_rx_staging_pool` exclusively for this op;
    // skip redundant atomic slot lock.
    let op = RioOpState::acquire_with_extra(buf.extend_lifetime(), crate::slab::BorrowedLocks::Empty, extra);
    let ctx_ptr = op.as_ptr().cast::<c_void>();
    let ok = {
        let rq = inner.rq.lock();
        // SAFETY: `rio_buf` references an exclusively owned registered slot pinned by `op`.
        unsafe { recv_fn(*rq, &raw const rio_buf, 1, 0, ctx_ptr) }
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        // SAFETY: Submission rejected; sole owner recycles `op`.
        unsafe {
            RioOpState::recycle_sole_owner(op);
        }
        inner.rio.end_op();
        return Err(err);
    }
    Ok(RioBorrowOpFuture::new(op, &inner.rio))
}

async fn read_at_most_impl<A: Allocator + Clone + Send + 'static>(
    inner: &RioSocketInner,
    len: usize,
    mut into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if len == 0 {
        return Ok((0, into));
    }
    if let Some(fut) = submit_rio_recv_buf(inner, &mut into, len)? {
        let n = fut.await? as usize;
        // SAFETY: Kernel initialized `n` bytes in `into`.
        unsafe {
            into.advance(n);
        }
        return Ok((n, into));
    }

    let mut staging = inner.rio.acquire_rx_staging_buf_async(&inner.recv_pool).await;
    let want = len.min(staging.remaining_capacity());
    let fut = submit_rio_recv_exclusive_slot(inner, &mut staging, want)?;
    let n = fut.await? as usize;
    // SAFETY: Kernel initialized `n` bytes in `staging`.
    unsafe {
        staging.advance(n);
    }
    let view = staging.into_view();
    for s in view.slices() {
        into.put_slice(s);
    }
    Ok((n, into))
}

async fn read_more_impl<A: Allocator + Clone + Send + 'static>(
    inner: &RioSocketInner,
    into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    let want = inner.recv_pool.slot_size();
    read_at_most_impl(inner, want, into).await
}

async fn read_any_impl(inner: &RioSocketInner) -> io::Result<BytesBuf> {
    let (mut buf, private_staging) = inner.rio.acquire_rx_staging_buf_with_origin_async(&inner.recv_pool).await;
    let cap = buf.remaining_capacity();
    let n = submit_rio_recv_exclusive_slot(inner, &mut buf, cap)?.await? as usize;
    // SAFETY: Kernel initialized `n` bytes in `buf`.
    unsafe {
        buf.advance(n);
    }
    if private_staging {
        buf = copy_out_private_staging(buf);
    }
    Ok(buf)
}

fn flush_staging_slot(rio: &RioEngine, staging: Option<(BytesBuf, usize, usize)>, prepared: &mut SmallVec<[PreparedRioOp; 16]>) {
    if let Some((buf, base_addr, len)) = staging
        && len > 0
    {
        rio.stats.shadow_copy_sends.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let rio_buf = rio.rio_buf_for_tx_staging(base_addr, len);
        let guard = buf.extend_lifetime();
        prepared.push(PreparedRioOp {
            rio_buf,
            locks: crate::slab::BorrowedLocks::Empty,
            guard,
            extra: RioExtraGuard::None,
        });
    }
}

async fn prepare_send_batch(rio: &RioEngine, data: &BytesView, max_slot: usize) -> SmallVec<[PreparedRioOp; 16]> {
    let mut prepared = SmallVec::<[PreparedRioOp; 16]>::new();
    let mut staging: Option<(BytesBuf, usize, usize)> = None;
    for slice in data.slices() {
        let mut rem = slice;
        let mut stop_batch = false;
        while !rem.is_empty() {
            let n = rem.len().min(max_slot);
            if let Some(zc) = rio.try_prepare_zero_copy_send(data, &rem[..n]) {
                flush_staging_slot(rio, staging.take(), &mut prepared);
                if prepared.len() >= 16 {
                    stop_batch = true;
                    break;
                }
                prepared.push(zc);
                rem = &rem[n..];
                continue;
            }

            // Coalesce consecutive unregistered or contended slices into one TX staging slot
            // to minimize `RIOSend` calls, `RioOpState`s, and CQ completions.
            loop {
                let needs_slot = match &staging {
                    Some((buf, _, len)) => *len >= buf.remaining_capacity(),
                    None => true,
                };
                if needs_slot {
                    flush_staging_slot(rio, staging.take(), &mut prepared);
                    if prepared.len() >= 16 {
                        stop_batch = true;
                        break;
                    }
                    let mut fresh = if let Some(buf) = rio.try_acquire_tx_staging_buf() {
                        buf
                    } else if !prepared.is_empty() {
                        // Flush the already-prepared prefix so completing it frees TX slots
                        // without deadlocking when this task holds the only free slot(s).
                        stop_batch = true;
                        break;
                    } else {
                        rio.acquire_tx_staging_buf_async().await
                    };
                    let base_addr = fresh.first_unfilled_slice().as_ptr().addr();
                    staging = Some((fresh, base_addr, 0));
                }
                let (buf, _, filled) = staging.as_mut().expect("staging ensured above");
                let unfilled = buf.first_unfilled_slice();
                let dst = &mut unfilled[*filled..];
                let copy_len = rem.len().min(dst.len());
                // SAFETY: `rem` and `dst` are disjoint live buffers of at least `copy_len` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(rem.as_ptr(), dst.as_mut_ptr().cast::<u8>(), copy_len);
                }
                *filled += copy_len;
                rem = &rem[copy_len..];
                if rem.is_empty() {
                    break;
                }
            }
            if stop_batch {
                break;
            }
        }
        if stop_batch || prepared.len() >= 16 {
            break;
        }
    }
    flush_staging_slot(rio, staging.take(), &mut prepared);
    prepared
}

async fn write_impl(inner: &RioSocketInner, mut data: BytesView) -> io::Result<()> {
    let send_fn = inner.rio.fns.0.RIOSend.ok_or_else(|| io::Error::other("RIOSend missing"))?;
    let max_slot = inner.rio.max_send_slot_size();

    // Fast path: single-slice send fitting inside one slot — skips both `SmallVec`s and `Arc::clone`.
    if data.slices().len() == 1 && !data.is_empty() && data.len() <= max_slot {
        let slice = data.first_slice();
        let prepared = inner.rio.prepare_send_slice_async(&data, slice).await;
        inner.rio.try_begin_op()?;
        let rio_buf = prepared.rio_buf;
        let op = RioOpState::acquire_prepared(prepared);
        let ctx_ptr = op.as_ptr().cast::<c_void>();
        let ok = {
            let rq = inner.rq.lock();
            // SAFETY: `rio_buf` is registered, exclusively locked, and pinned by `op`.
            unsafe { send_fn(*rq, &raw const rio_buf, 1, 0, ctx_ptr) }
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: Rejected submission; sole owner recycles `op`.
            unsafe {
                RioOpState::recycle_sole_owner(op);
            }
            inner.rio.end_op();
            return Err(err);
        }
        let n = RioBorrowOpFuture::new(op, &inner.rio).await? as usize;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "RIOSend returned 0 bytes"));
        }
        if n == data.len() {
            return Ok(());
        }
        data.advance(n);
    }

    while !data.is_empty() {
        let prepared = prepare_send_batch(&inner.rio, &data, max_slot).await;
        if prepared.is_empty() {
            break;
        }

        let last_idx = prepared.len() - 1;
        let mut futures = SmallVec::<[RioBorrowOpFuture<'_>; 16]>::new();
        {
            let rq = inner.rq.lock();
            for (idx, item) in prepared.into_iter().enumerate() {
                if let Err(err) = inner.rio.try_begin_op() {
                    if idx > 0 {
                        // SAFETY: Zero-buffer commit flushes previously deferred `RIOSend` calls on `*rq`.
                        let _ = unsafe { send_fn(*rq, ptr::null(), 0, 0, ptr::null_mut()) };
                    }
                    return Err(err);
                }
                let flags = if idx == last_idx { 0 } else { RIO_MSG_DEFER };
                let rio_buf = item.rio_buf;
                let op = RioOpState::acquire_prepared(item);
                let ctx_ptr = op.as_ptr().cast::<c_void>();
                // SAFETY: `rio_buf` is registered, exclusively locked, and pinned by `op`.
                let ok = unsafe { send_fn(*rq, &raw const rio_buf, 1, flags, ctx_ptr) };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    // SAFETY: Rejected submission; sole owner recycles `op`.
                    unsafe {
                        RioOpState::recycle_sole_owner(op);
                    }
                    inner.rio.end_op();
                    // Commit any earlier deferred sends in this batch so their buffers do not stall.
                    if idx > 0 {
                        // SAFETY: Zero-buffer commit flushes previously deferred `RIOSend` calls on `*rq`.
                        let _ = unsafe { send_fn(*rq, ptr::null(), 0, 0, ptr::null_mut()) };
                    }
                    return Err(err);
                }
                futures.push(RioBorrowOpFuture::new(op, &inner.rio));
            }
        }

        let mut sent_total = 0usize;
        for fut in futures {
            let n = fut.await? as usize;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "RIOSend returned 0 bytes"));
            }
            sent_total += n;
        }
        data.advance(sent_total);
    }
    Ok(())
}

struct PendingUdpRecv {
    buf: BytesBuf,
    addr_slot: usize,
    fut: RioOpFuture,
}

pub(crate) struct RioUdpSocket {
    socket: SOCKET,
    rq: Mutex<RIO_RQ>,
    rio: Arc<RioEngine>,
    recv_pool: crate::slab::RecvPool,
    custom_reg: Option<Arc<RioRegisteredPool>>,
    recv_buf_id: RIO_BUFFERID,
    recv_base: usize,
    recv_region_len: usize,
    _context: ContextHandle<WindowsIoContext>,
    addr_region: Arc<PinnedRegion>,
    addr_buf_id: RIO_BUFFERID,
    preposted: VecDeque<PendingUdpRecv>,
    free_addr_slots: SmallVec<[usize; UDP_PREPOST_RECV_COUNT]>,
    free_send_slots: Arc<Mutex<SmallVec<[usize; UDP_SEND_ADDR_COUNT]>>>,
}

// SAFETY: `RIO_RQ` is synchronized under `Mutex`; `PinnedRegion` and `RioEngine` are `Send + Sync`.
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
        // SAFETY: Owned RIO UDP socket closed once on drop.
        unsafe {
            closesocket(self.socket);
        }
    }
}

impl RioUdpSocket {
    pub(crate) fn bind(
        context: ContextHandle<WindowsIoContext>,
        addr: SocketAddr,
        recv_pool: Option<crate::slab::RecvPool>,
    ) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let rio = shared.rio()?;
        // RIO UDP drops incoming datagrams whenever the socket's RQ has zero posted receives, so
        // each socket must pre-post receives at `bind()` time. By default, give each socket its
        // own registered `RecvPool` (bypassing `SlabRegistry`'s fixed capacity and unregistering
        // on drop) so idle UDP sockets cannot exhaust the shared worker RX pool or starve TCP/UDP
        // on the same worker.
        let (recv_pool, recv_buf_id, custom_reg) = if let Some(pool) = recv_pool {
            let (buf_id, reg) = rio.acquire_pool_registration(pool.pool())?;
            (pool, buf_id, reg)
        } else {
            let slab = PinnedSlabPool::new(rio.recv_pool.slot_size(), UDP_SOCKET_POOL_SLOTS)?;
            let buf_id = rio.register_region(slab.region())?;
            (crate::slab::RecvPool::new(slab), buf_id, None)
        };
        let recv_base = recv_pool.pool().base().as_ptr().addr();
        let recv_region_len = recv_pool.pool().region().len();
        let raw_addr = to_sockaddr_in(addr)?;
        // SAFETY: Creating IPv4 RIO UDP socket.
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
        let socket = SocketGuard::new(socket);
        // SAFETY: Binding fresh UDP socket to `raw_addr`.
        if unsafe {
            bind(
                socket.raw(),
                (&raw const raw_addr).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
            )
        } == SOCKET_ERROR
        {
            return Err(io::Error::last_os_error());
        }
        let create_rq_fn = rio
            .fns
            .0
            .RIOCreateRequestQueue
            .ok_or_else(|| io::Error::other("RIOCreateRequestQueue missing"))?;
        let cq = rio.cq_handle();
        // SAFETY: Creating RIO RQ on live UDP socket.
        let rq = unsafe { create_rq_fn(socket.raw(), 32, 1, 32, 1, cq, cq, ptr::null_mut()) };
        if rq == RIO_INVALID_RQ {
            return Err(io::Error::last_os_error());
        }
        let addr_region = Arc::new(PinnedRegion::allocate(4096)?);
        let addr_buf_id = rio.register_region(&addr_region)?;
        let free_send_slots = Arc::new(Mutex::new((UDP_SEND_ADDR_BASE..UDP_SEND_ADDR_BASE + UDP_SEND_ADDR_COUNT).collect()));

        let mut udp = Self {
            socket: socket.into_raw(),
            rq: Mutex::new(rq),
            rio,
            recv_pool,
            custom_reg,
            recv_buf_id,
            recv_base,
            recv_region_len,
            _context: context,
            addr_region,
            addr_buf_id,
            preposted: VecDeque::with_capacity(UDP_PREPOST_RECV_COUNT),
            free_addr_slots: SmallVec::new(),
            free_send_slots,
        };
        for slot in 0..UDP_PREPOST_RECV_COUNT {
            match udp.post_recv_slot(slot) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    udp.free_addr_slots.push(slot);
                }
                Err(err) => return Err(err),
            }
        }
        Ok(udp)
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.socket)
    }

    fn refill_free_slots(&mut self) {
        while let Some(slot) = self.free_addr_slots.pop() {
            if self.post_recv_slot(slot).is_err() {
                self.free_addr_slots.push(slot);
                break;
            }
        }
    }

    fn post_recv_slot(&mut self, addr_slot: usize) -> io::Result<()> {
        let buf = self
            .recv_pool
            .try_acquire_buf()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "RIO pinned slab pool exhausted"))?;
        self.post_recv_slot_with_buf(addr_slot, buf)
    }

    fn post_recv_slot_with_buf(&mut self, addr_slot: usize, mut buf: BytesBuf) -> io::Result<()> {
        let (ptr_addr, cap) = {
            let unfilled = buf.first_unfilled_slice();
            (unfilled.as_ptr().addr(), unfilled.len())
        };
        let end_addr = ptr_addr
            .checked_add(cap)
            .ok_or_else(|| io::Error::other("RIO UDP receive buffer address overflow"))?;
        if ptr_addr < self.recv_base || end_addr > self.recv_base + self.recv_region_len {
            return Err(io::Error::other("fresh RecvPool slot outside RIO UDP registered region"));
        }
        let data_rio = RIO_BUF {
            BufferId: self.recv_buf_id,
            Offset: u32::try_from(ptr_addr - self.recv_base).expect("UDP slab offset fits u32"),
            Length: u32::try_from(cap).expect("UDP recv len fits u32"),
        };
        // `buf` was exclusively checked out from `self.recv_pool` (unique slot bit cleared);
        // `guard` retains a strong `RecvPool` reference keeping `self.recv_buf_id`'s `PinnedRegion`
        // registered until kernel completion.
        let guard = buf.extend_lifetime();
        let locks = crate::slab::BorrowedLocks::Empty;
        let addr_rio = RIO_BUF {
            BufferId: self.addr_buf_id,
            Offset: u32::try_from(addr_slot * UDP_ADDR_SLOT_STRIDE).expect("addr offset fits u32"),
            Length: u32::try_from(size_of::<SOCKADDR_INET>()).expect("SOCKADDR_INET fits u32"),
        };
        let recv_ex = self
            .rio
            .fns
            .0
            .RIOReceiveEx
            .ok_or_else(|| io::Error::other("RIOReceiveEx missing"))?;
        self.rio.try_begin_op()?;
        // Retain `addr_region` and any custom `RioRegisteredPool` inside `RioOpState` so
        // dropping `RioUdpSocket` while pre-posted receives remain in flight cannot
        // deregister/unmap address or receive memory before completion.
        let op = RioOpState::acquire_with_extra(
            guard,
            locks,
            RioExtraGuard::Region {
                _region: Arc::clone(&self.addr_region),
                reg: self.custom_reg.clone(),
            },
        );
        let ctx_ptr = op.as_ptr().cast::<c_void>();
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
            // SAFETY: Rejected submission; sole owner recycles `op`.
            unsafe {
                RioOpState::recycle_sole_owner(op);
            }
            self.rio.end_op();
            return Err(err);
        }
        self.preposted.push_back(PendingUdpRecv {
            buf,
            addr_slot,
            fut: RioOpFuture::new(op, Arc::clone(&self.rio)),
        });
        Ok(())
    }

    pub(crate) async fn recv_from(&mut self) -> io::Result<(BytesView, SocketAddr)> {
        self.refill_free_slots();
        if self.preposted.is_empty() {
            if self.free_addr_slots.is_empty() {
                return Err(io::Error::other("RIO UDP socket has no available receive address slots"));
            }
            // Acquire the buffer BEFORE popping an address slot so canceling/dropping
            // this future while awaiting a slab buffer never leaks an address slot.
            let buf = self.recv_pool.acquire_buf_async().await;
            let slot = self
                .free_addr_slots
                .pop()
                .ok_or_else(|| io::Error::other("RIO UDP socket has no available receive address slots"))?;
            if let Err(err) = self.post_recv_slot_with_buf(slot, buf) {
                self.free_addr_slots.push(slot);
                return Err(err);
            }
        }
        // Poll the front pre-posted entry IN PLACE so dropping/canceling this future
        // leaves the pending `RIOReceiveEx` intact on the socket instead of leaking a slot.
        let res = {
            let front = self.preposted.front_mut().expect("preposted ensured non-empty above");
            (&mut front.fut).await
        };
        // Once the front future resolves (Ok OR Err), pop it and recycle `addr_slot` so a
        // subsequent `recv_from()` never re-polls a consumed future.
        let PendingUdpRecv { mut buf, addr_slot, .. } = self.preposted.pop_front().expect("front checked Some above");
        let n = match res {
            Ok(bytes) => bytes as usize,
            Err(e) => {
                if self.post_recv_slot(addr_slot).is_err() {
                    self.free_addr_slots.push(addr_slot);
                }
                return Err(e);
            }
        };
        // SAFETY: Kernel initialized `n` bytes in `buf` and wrote `SOCKADDR_INET` to `addr_slot`.
        unsafe {
            buf.advance(n);
        }
        let peer = {
            let base = self.addr_region.base().as_ptr();
            // SAFETY: `addr_slot * UDP_ADDR_SLOT_STRIDE` is within the 4 KiB page-aligned `addr_region`.
            #[expect(clippy::cast_ptr_alignment, reason = "4 KiB page-aligned region with 64 B stride")]
            let addr_ptr = unsafe { base.add(addr_slot * UDP_ADDR_SLOT_STRIDE) }.cast::<SOCKADDR_INET>();
            // SAFETY: Kernel wrote valid IPv4 `SOCKADDR_INET` before completing `RIOReceiveEx`.
            let inet = unsafe { ptr::read_unaligned(addr_ptr) };
            // SAFETY: Socket is IPv4 (`AF_INET`).
            let v4 = unsafe { inet.Ipv4 };
            from_sockaddr_in(&v4)
        };
        // Replenish without losing the already-received datagram if the pool is momentarily empty.
        if self.post_recv_slot(addr_slot).is_err() {
            self.free_addr_slots.push(addr_slot);
        }
        Ok((buf.into_view(), peer))
    }

    pub(crate) async fn recv_from_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        mut into: BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(usize, SocketAddr, BytesBuf<A>)> {
        let (view, peer) = self.recv_from().await?;
        let take = view.len().min(max_len);
        let sub = view.range(0..take);
        for s in sub.slices() {
            into.put_slice(s);
        }
        Ok((take, peer, into))
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.rio.tx_allocator()
    }

    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "matches cross-backend UdpSocket::send_to(&mut self) signature"
    )]
    pub(crate) async fn send_to(&mut self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        let total_len = data.len();
        if total_len > self.rio.max_send_slot_size() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "UDP datagram exceeds registered slab slot size",
            ));
        }
        let target_v4 = to_sockaddr_in(target)?;
        // Reserve one send address slot until kernel completion so cancelling `send_to(A)` and
        // immediately calling `send_to(B)` never overwrites an in-flight destination address.
        let send_slot = self
            .free_send_slots
            .lock()
            .pop()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "RIO UDP send address slots exhausted"))?;
        let mut slot_guard = RioExtraGuard::SendAddrSlot {
            _region: Arc::clone(&self.addr_region),
            reg: None,
            pool: Arc::clone(&self.free_send_slots),
            slot: send_slot,
        };
        // SAFETY: `SOCKADDR_INET` is a plain POD union valid when zeroed.
        let mut inet: SOCKADDR_INET = unsafe { std::mem::zeroed() };
        inet.Ipv4 = target_v4;
        let addr_offset = send_slot * UDP_ADDR_SLOT_STRIDE;
        {
            let base = self.addr_region.base().as_ptr();
            // SAFETY: `addr_offset + size_of::<SOCKADDR_INET>()` fits within 4 KiB `addr_region`.
            #[expect(clippy::cast_ptr_alignment, reason = "4 KiB page-aligned region with 64 B stride")]
            let dst = unsafe { base.add(addr_offset) }.cast::<SOCKADDR_INET>();
            // SAFETY: `send_slot` was exclusively popped from `free_send_slots` until kernel completes.
            unsafe {
                ptr::write_unaligned(dst, inet);
            }
        }
        let addr_rio = RIO_BUF {
            BufferId: self.addr_buf_id,
            Offset: u32::try_from(addr_offset).expect("addr offset fits u32"),
            Length: u32::try_from(size_of::<SOCKADDR_INET>()).expect("SOCKADDR_INET fits u32"),
        };

        let single_view = if data.slices().len() <= 1 {
            data
        } else {
            let mut tmp = self.rio.acquire_tx_staging_buf_async().await;
            for s in data.slices() {
                tmp.put_slice(s);
            }
            tmp.into_view()
        };
        let slice = single_view.first_slice();
        if slice.len() != total_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "UDP datagram could not fit contiguously in one registered slab slot",
            ));
        }
        let prepared = self.rio.prepare_send_slice_async(&single_view, slice).await;
        if prepared.rio_buf.Length as usize != total_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "UDP datagram exceeds single registered slab slot",
            ));
        }
        let send_ex = self.rio.fns.0.RIOSendEx.ok_or_else(|| io::Error::other("RIOSendEx missing"))?;
        self.rio.try_begin_op()?;
        let data_rio = prepared.rio_buf;
        slot_guard.attach_pool_reg(prepared.extra.into_pool_reg());
        let op = RioOpState::acquire_with_extra(prepared.guard, prepared.locks, slot_guard);
        let ctx_ptr = op.as_ptr().cast::<c_void>();
        let ok = {
            let rq = self.rq.lock();
            // SAFETY: Both `data_rio` and `addr_rio` reference registered buffers pinned until completion.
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
            // SAFETY: Rejected submission; sole owner recycles `op`.
            unsafe {
                RioOpState::recycle_sole_owner(op);
            }
            self.rio.end_op();
            return Err(err);
        }
        let n = RioBorrowOpFuture::new(op, &self.rio).await? as usize;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future as _;
    use std::pin::pin;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::task::{Context, Poll, Waker};

    use windows_sys::Win32::Networking::WinSock::RIO_EXTENSION_FUNCTION_TABLE;

    use super::*;
    use crate::arch::windows::RioFnTable;

    struct StubRioCall {
        buf: RIO_BUF,
        op: NonNull<RioOpState>,
    }

    // SAFETY: `StubRioCall` is only accessed under `STUB_*_QUEUE`'s mutex in synchronized tests.
    unsafe impl Send for StubRioCall {}

    static STUB_TEST_LOCK: Mutex<()> = Mutex::new(());
    static STUB_RECV_QUEUE: Mutex<VecDeque<StubRioCall>> = Mutex::new(VecDeque::new());
    static STUB_SEND_QUEUE: Mutex<VecDeque<StubRioCall>> = Mutex::new(VecDeque::new());
    static STUB_NEXT_BUF_ID: AtomicIsize = AtomicIsize::new(1000);
    static STUB_REGISTERED_IDS: Mutex<Vec<RIO_BUFFERID>> = Mutex::new(Vec::new());
    static STUB_DEREGISTERED_IDS: Mutex<Vec<RIO_BUFFERID>> = Mutex::new(Vec::new());

    fn reset_stub_state() {
        STUB_RECV_QUEUE.lock().clear();
        STUB_SEND_QUEUE.lock().clear();
        STUB_REGISTERED_IDS.lock().clear();
        STUB_DEREGISTERED_IDS.lock().clear();
        STUB_NEXT_BUF_ID.store(1000, Ordering::Relaxed);
    }

    unsafe extern "system" fn stub_rio_register_buffer(_data_buffer: *const u8, _data_length: u32) -> RIO_BUFFERID {
        let id = STUB_NEXT_BUF_ID.fetch_add(1, Ordering::Relaxed);
        STUB_REGISTERED_IDS.lock().push(id);
        id
    }

    unsafe extern "system" fn stub_rio_deregister_buffer(buffer_id: RIO_BUFFERID) {
        STUB_DEREGISTERED_IDS.lock().push(buffer_id);
    }

    unsafe extern "system" fn stub_rio_receive(
        _socket_queue: RIO_RQ,
        data: *const RIO_BUF,
        data_buffer_count: u32,
        _flags: u32,
        request_context: *const c_void,
    ) -> i32 {
        if data_buffer_count == 0 || data.is_null() || request_context.is_null() {
            return 1;
        }
        // SAFETY: Caller passed a valid `&raw const rio_buf`.
        let buf = unsafe { *data };
        let op = NonNull::new(request_context.cast_mut().cast::<RioOpState>()).unwrap();
        STUB_RECV_QUEUE.lock().push_back(StubRioCall { buf, op });
        1
    }

    unsafe extern "system" fn stub_rio_send(
        _socket_queue: RIO_RQ,
        data: *const RIO_BUF,
        data_buffer_count: u32,
        _flags: u32,
        request_context: *const c_void,
    ) -> i32 {
        if data_buffer_count == 0 || data.is_null() || request_context.is_null() {
            return 1;
        }
        // SAFETY: Caller passed a valid `&raw const rio_buf`.
        let buf = unsafe { *data };
        let op = NonNull::new(request_context.cast_mut().cast::<RioOpState>()).unwrap();
        STUB_SEND_QUEUE.lock().push_back(StubRioCall { buf, op });
        1
    }

    fn make_stub_fn_table() -> RioFnTable {
        // SAFETY: `RIO_EXTENSION_FUNCTION_TABLE` is a plain C struct of integers/Option fn pointers.
        let mut table: RIO_EXTENSION_FUNCTION_TABLE = unsafe { std::mem::zeroed() };
        table.RIORegisterBuffer = Some(stub_rio_register_buffer);
        table.RIODeregisterBuffer = Some(stub_rio_deregister_buffer);
        table.RIOReceive = Some(stub_rio_receive);
        table.RIOSend = Some(stub_rio_send);
        RioFnTable(table)
    }

    fn complete_next_recv(rio: &RioEngine, payload: &[u8]) -> RIO_BUFFERID {
        let call = STUB_RECV_QUEUE.lock().pop_front().unwrap();
        assert!(payload.len() <= call.buf.Length as usize);
        let dst = rio.test_rx_region_ptr(call.buf.BufferId, call.buf.Offset as usize);
        // SAFETY: `dst` points into the exclusively owned registered slot pinned by `call.op`.
        unsafe {
            ptr::copy_nonoverlapping(payload.as_ptr(), dst, payload.len());
        }
        // SAFETY: Kernel ref keeps `call.op` valid through `complete`.
        let op_ref = unsafe { &*call.op.as_ptr() };
        op_ref.complete(Ok(u32::try_from(payload.len()).unwrap()));
        // SAFETY: Releasing kernel ref on completion.
        unsafe {
            RioOpState::release(call.op);
        }
        rio.end_op();
        call.buf.BufferId
    }

    fn complete_next_send(rio: &RioEngine) -> RIO_BUFFERID {
        let call = STUB_SEND_QUEUE.lock().pop_front().unwrap();
        // SAFETY: Kernel ref keeps `call.op` valid through `complete`.
        let op_ref = unsafe { &*call.op.as_ptr() };
        op_ref.complete(Ok(call.buf.Length));
        // SAFETY: Releasing kernel ref on completion.
        unsafe {
            RioOpState::release(call.op);
        }
        rio.end_op();
        call.buf.BufferId
    }

    #[test]
    fn rio_concurrent_reader_single_rx_slot_fallback_copies_out_and_preserves_cancellation() {
        let _guard = STUB_TEST_LOCK.lock();
        reset_stub_state();

        let slot_size = 4096;
        let rio = RioEngine::new_stub_for_test(make_stub_fn_table(), slot_size, 1, 1).unwrap();
        let (rx_buf_id, rx_staging_buf_id) = rio.test_rx_buf_ids();
        let inner = Arc::new(RioSocketInner {
            socket: !0usize,
            rq: Mutex::new(0),
            rio: Arc::clone(&rio),
            recv_pool: rio.recv_pool.clone(),
            custom_reg: None,
            _context: None,
        });
        let mut reader = RioConcurrentReader {
            inner,
            target_in_flight: 1,
            pending: VecDeque::new(),
            eof: false,
        };
        let mut tcx = Context::from_waker(Waker::noop());

        // 1) First receive claims the sole shared RX slot (`rx_buf_id`) and caller retains it
        //    (matching `ReadExt::read_exactly(slot_size + 1)` holding chunk 1 in its accumulator).
        let chunk1 = vec![0xA5_u8; slot_size];
        let held1 = {
            let mut fut = pin!(reader.read_next());
            assert!(matches!(fut.as_mut().poll(&mut tcx), Poll::Pending));
            assert_eq!(STUB_RECV_QUEUE.lock().len(), 1);
            assert_eq!(complete_next_recv(&rio, &chunk1), rx_buf_id);
            match fut.as_mut().poll(&mut tcx) {
                Poll::Ready(Ok(buf)) => buf,
                other => panic!("expected Ready(Ok), got {other:?}"),
            }
        };
        assert_eq!(held1.len(), slot_size);
        assert!(rio.recv_pool.try_acquire_buf().is_none(), "caller retains the sole RX slot");
        assert!(reader.pending.is_empty());

        // 2) Second receive while the sole RX slot is retained must fall back to the kernel-only
        //    `private_rx_staging_pool` (`rx_staging_buf_id`). Poll once (`Pending`) and drop
        //    (cancel) the future to verify cancellation keeps the staged receive queued intact.
        {
            let mut canceled_fut = pin!(reader.read_next());
            assert!(matches!(canceled_fut.as_mut().poll(&mut tcx), Poll::Pending));
        }
        assert_eq!(reader.pending.len(), 1, "canceled fallback receive must remain queued");
        assert_eq!(STUB_RECV_QUEUE.lock().len(), 1);
        assert!(
            rio.private_rx_staging_pool().try_acquire_buf().is_none(),
            "private staging slot is held strictly by the in-flight RIOReceive"
        );

        // 3) Complete the preserved receive and call `read_next()` again: it must NOT post a
        //    second receive, must return the exact bytes in a copied Global buffer, and must
        //    immediately release the `private_rx_staging_pool` slot while `held1` and `held2`
        //    remain alive.
        let chunk2 = b"second-chunk-past-slot-size";
        assert_eq!(complete_next_recv(&rio, chunk2), rx_staging_buf_id);
        let held2 = {
            let mut fut = pin!(reader.read_next());
            match fut.as_mut().poll(&mut tcx) {
                Poll::Ready(Ok(buf)) => buf,
                other => panic!("expected Ready(Ok), got {other:?}"),
            }
        };
        assert_eq!(held2.peek().to_vec(), chunk2);
        assert!(STUB_RECV_QUEUE.lock().is_empty());
        assert!(
            rio.private_rx_staging_pool().try_acquire_buf().is_some(),
            "private RX staging slot must be released immediately after copying out"
        );
        assert!(rio.recv_pool.try_acquire_buf().is_none(), "`held1` still owns the sole RX slot");

        // 4) A third receive while both `held1` and `held2` are still retained reuses the
        //    released `private_rx_staging_pool` slot without deadlocking.
        let chunk3 = b"third-chunk-reuses-staging";
        let held3 = {
            let mut fut = pin!(reader.read_next());
            assert!(matches!(fut.as_mut().poll(&mut tcx), Poll::Pending));
            assert_eq!(complete_next_recv(&rio, chunk3), rx_staging_buf_id);
            match fut.as_mut().poll(&mut tcx) {
                Poll::Ready(Ok(buf)) => buf,
                other => panic!("expected Ready(Ok), got {other:?}"),
            }
        };
        assert_eq!(held3.peek().to_vec(), chunk3);
        assert!(rio.private_rx_staging_pool().try_acquire_buf().is_some());

        // 5) Releasing `held1` returns subsequent receives to the zero-copy `rx_pool` path.
        drop(held1);
        drop(held2);
        drop(held3);
        let chunk4 = b"back-to-rx-pool";
        let got4 = {
            let mut fut = pin!(reader.read_next());
            assert!(matches!(fut.as_mut().poll(&mut tcx), Poll::Pending));
            assert_eq!(complete_next_recv(&rio, chunk4), rx_buf_id);
            match fut.as_mut().poll(&mut tcx) {
                Poll::Ready(Ok(buf)) => buf,
                other => panic!("expected Ready(Ok), got {other:?}"),
            }
        };
        assert_eq!(got4.peek().to_vec(), chunk4);
        drop(got4);
        // Drain any queued receive posted by `refill()` on drop cleanly.
        while !STUB_RECV_QUEUE.lock().is_empty() {
            let _ = complete_next_recv(&rio, b"");
        }
    }

    #[test]
    fn rio_read_any_single_rx_slot_falls_back_to_private_staging_without_deadlock() {
        let _guard = STUB_TEST_LOCK.lock();
        reset_stub_state();

        let rio = RioEngine::new_stub_for_test(make_stub_fn_table(), 4096, 1, 1).unwrap();
        let (rx_buf_id, rx_staging_buf_id) = rio.test_rx_buf_ids();
        let inner = Arc::new(RioSocketInner {
            socket: !0usize,
            rq: Mutex::new(0),
            rio: Arc::clone(&rio),
            recv_pool: rio.recv_pool.clone(),
            custom_reg: None,
            _context: None,
        });
        let mut tcx = Context::from_waker(Waker::noop());

        let held1 = {
            let mut fut = pin!(read_any_impl(&inner));
            assert!(matches!(fut.as_mut().poll(&mut tcx), Poll::Pending));
            assert_eq!(complete_next_recv(&rio, b"first"), rx_buf_id);
            match fut.as_mut().poll(&mut tcx) {
                Poll::Ready(Ok(buf)) => buf,
                other => panic!("expected Ready(Ok), got {other:?}"),
            }
        };
        assert_eq!(held1.peek().to_vec(), b"first");
        assert!(rio.recv_pool.try_acquire_buf().is_none());

        let held2 = {
            let mut fut = pin!(read_any_impl(&inner));
            assert!(matches!(fut.as_mut().poll(&mut tcx), Poll::Pending));
            assert_eq!(complete_next_recv(&rio, b"second"), rx_staging_buf_id);
            match fut.as_mut().poll(&mut tcx) {
                Poll::Ready(Ok(buf)) => buf,
                other => panic!("expected Ready(Ok), got {other:?}"),
            }
        };
        assert_eq!(held2.peek().to_vec(), b"second");
        assert!(rio.private_rx_staging_pool().try_acquire_buf().is_some());
        drop(held1);
        drop(held2);
    }

    #[test]
    fn rio_custom_recv_pools_reclaim_and_deduplicate_registrations() {
        let _guard = STUB_TEST_LOCK.lock();
        reset_stub_state();

        let rio = RioEngine::new_stub_for_test(make_stub_fn_table(), 4096, 2, 1).unwrap();
        let mut tcx = Context::from_waker(Waker::noop());

        // 1) Register, exercise (receive + zero-copy send), and drop 20 distinct custom pools
        //    (> MAX_REGISTERED_SLABS = 16). Every pool must register cleanly, deregister on
        //    socket drop, and leave zero stale entries in `RioEngine`.
        for idx in 0..20usize {
            let slab = PinnedSlabPool::new(4096, 2).unwrap();
            let recv_pool = crate::slab::RecvPool::new(slab);
            let (custom_buf_id, custom_reg) = rio.acquire_pool_registration(recv_pool.pool()).unwrap();
            assert!(custom_reg.is_some());
            assert_eq!(rio.active_custom_pool_count(), 1);
            assert_eq!(rio.custom_pool_table_len(), 1);

            let inner = Arc::new(RioSocketInner {
                socket: !0usize,
                rq: Mutex::new(0),
                rio: Arc::clone(&rio),
                recv_pool,
                custom_reg,
                _context: None,
            });
            let payload = format!("custom-pool-{idx}");
            let got = {
                let mut fut = pin!(read_any_impl(&inner));
                assert!(matches!(fut.as_mut().poll(&mut tcx), Poll::Pending));
                assert_eq!(complete_next_recv(&rio, payload.as_bytes()), custom_buf_id);
                match fut.as_mut().poll(&mut tcx) {
                    Poll::Ready(Ok(buf)) => buf,
                    other => panic!("expected Ready(Ok), got {other:?}"),
                }
            };
            assert_eq!(got.peek(), payload.as_bytes());
            let view = got.into_view();
            {
                let mut send_fut = pin!(write_impl(&inner, view));
                assert!(matches!(send_fut.as_mut().poll(&mut tcx), Poll::Pending));
                assert_eq!(complete_next_send(&rio), custom_buf_id);
                assert!(matches!(send_fut.as_mut().poll(&mut tcx), Poll::Ready(Ok(()))));
            }
            drop(inner);

            assert_eq!(rio.active_custom_pool_count(), 0);
            assert_eq!(rio.custom_pool_table_len(), 0);
            assert_eq!(STUB_DEREGISTERED_IDS.lock().last().copied(), Some(custom_buf_id));
        }
        assert_eq!(STUB_REGISTERED_IDS.lock().len(), 20);
        assert_eq!(STUB_DEREGISTERED_IDS.lock().len(), 20);

        // 2) Deduplication: two sockets sharing one custom pool reuse a single RIO registration
        //    and deregister only once both sockets drop.
        let shared_pool = crate::slab::RecvPool::new(PinnedSlabPool::new(4096, 2).unwrap());
        let (shared_id_1, reg_1) = rio.acquire_pool_registration(shared_pool.pool()).unwrap();
        let (shared_id_2, reg_2) = rio.acquire_pool_registration(shared_pool.pool()).unwrap();
        assert_eq!(shared_id_1, shared_id_2);
        assert!(Arc::ptr_eq(reg_1.as_ref().unwrap(), reg_2.as_ref().unwrap()));
        assert_eq!(STUB_REGISTERED_IDS.lock().len(), 21);
        assert_eq!(rio.active_custom_pool_count(), 1);
        drop(reg_1);
        assert_eq!(STUB_DEREGISTERED_IDS.lock().len(), 20, "must remain registered while reg_2 lives");
        drop(reg_2);
        assert_eq!(STUB_DEREGISTERED_IDS.lock().len(), 21);
        assert_eq!(STUB_DEREGISTERED_IDS.lock().last().copied(), Some(shared_id_1));
        assert_eq!(rio.active_custom_pool_count(), 0);
        assert_eq!(rio.custom_pool_table_len(), 0);
    }

    #[test]
    fn rio_custom_recv_pool_defers_deregister_until_in_flight_ops_complete() {
        let _guard = STUB_TEST_LOCK.lock();
        reset_stub_state();

        let rio = RioEngine::new_stub_for_test(make_stub_fn_table(), 4096, 2, 1).unwrap();
        let mut tcx = Context::from_waker(Waker::noop());
        let custom_pool = crate::slab::RecvPool::new(PinnedSlabPool::new(4096, 2).unwrap());
        let (inflight_buf_id, inflight_reg) = rio.acquire_pool_registration(custom_pool.pool()).unwrap();
        let custom_inner = Arc::new(RioSocketInner {
            socket: !0usize,
            rq: Mutex::new(0),
            rio: Arc::clone(&rio),
            recv_pool: custom_pool,
            custom_reg: inflight_reg,
            _context: None,
        });
        let retained_view = {
            let mut fut = pin!(read_any_impl(&custom_inner));
            assert!(matches!(fut.as_mut().poll(&mut tcx), Poll::Pending));
            assert_eq!(complete_next_recv(&rio, b"retain-me"), inflight_buf_id);
            match fut.as_mut().poll(&mut tcx) {
                Poll::Ready(Ok(buf)) => buf.into_view(),
                other => panic!("expected Ready(Ok), got {other:?}"),
            }
        };

        // Post a `RIOReceive` and a zero-copy `RIOSend` on the custom pool, then cancel/drop
        // both futures AND drop `custom_inner` while the kernel ops are still pending.
        {
            let mut recv_fut = pin!(read_any_impl(&custom_inner));
            assert!(matches!(recv_fut.as_mut().poll(&mut tcx), Poll::Pending));
            let mut send_fut = pin!(write_impl(&custom_inner, retained_view.clone()));
            assert!(matches!(send_fut.as_mut().poll(&mut tcx), Poll::Pending));
            // A second concurrent send on the exact same custom-pool slot must detect slot-lock
            // contention and fall back to TX staging instead of double-submitting the slot.
            let mut contended_send = pin!(write_impl(&custom_inner, retained_view.clone()));
            assert!(matches!(contended_send.as_mut().poll(&mut tcx), Poll::Pending));
            assert_eq!(STUB_RECV_QUEUE.lock().len(), 1);
            assert_eq!(STUB_SEND_QUEUE.lock().len(), 2);
            let first_send = STUB_SEND_QUEUE.lock().pop_front().unwrap();
            assert_eq!(first_send.buf.BufferId, inflight_buf_id);
            let second_send_id = complete_next_send(&rio);
            assert_ne!(second_send_id, inflight_buf_id);
            assert!(matches!(contended_send.as_mut().poll(&mut tcx), Poll::Ready(Ok(()))));
            STUB_SEND_QUEUE.lock().push_front(first_send);
        }
        drop(custom_inner);

        assert_eq!(
            rio.active_custom_pool_count(),
            1,
            "custom registration must remain active until all in-flight ops complete"
        );
        assert!(STUB_DEREGISTERED_IDS.lock().is_empty());

        // Completing only the receive must still keep the registration live for the in-flight send.
        assert_eq!(complete_next_recv(&rio, b"late-rx"), inflight_buf_id);
        assert_eq!(rio.active_custom_pool_count(), 1);
        assert!(STUB_DEREGISTERED_IDS.lock().is_empty());

        // Completing the final in-flight send must immediately deregister `inflight_buf_id`.
        assert_eq!(complete_next_send(&rio), inflight_buf_id);
        assert_eq!(rio.active_custom_pool_count(), 0);
        assert_eq!(rio.custom_pool_table_len(), 0);
        assert_eq!(STUB_DEREGISTERED_IDS.lock().as_slice(), &[inflight_buf_id]);

        // Sending `retained_view` on another socket AFTER `inflight_buf_id` was unregistered
        // must safely fall back to TX staging and never submit the unregistered buffer ID.
        let default_inner = Arc::new(RioSocketInner {
            socket: !0usize,
            rq: Mutex::new(0),
            rio: Arc::clone(&rio),
            recv_pool: rio.recv_pool.clone(),
            custom_reg: None,
            _context: None,
        });
        let shadow_before = rio.stats.shadow_copy_sends.load(Ordering::Relaxed);
        {
            let mut send_fut = pin!(write_impl(&default_inner, retained_view));
            assert!(matches!(send_fut.as_mut().poll(&mut tcx), Poll::Pending));
            let used_id = complete_next_send(&rio);
            assert_ne!(used_id, inflight_buf_id);
            assert!(matches!(send_fut.as_mut().poll(&mut tcx), Poll::Ready(Ok(()))));
        }
        assert_eq!(rio.stats.shadow_copy_sends.load(Ordering::Relaxed), shadow_before + 1);
    }
}
