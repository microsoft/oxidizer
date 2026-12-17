// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Winsock RIO TCP listener, stream, zero-lock split halves, and
//! pipelined concurrent reader (`RioConcurrentReader`).

use std::alloc::Allocator;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::ptr;
use std::sync::Arc;

use arty::io::ContextHandle;
use arty::task::Context;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read, Write};
use parking_lot::Mutex;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IPPROTO_TCP, LINGER, LPFN_ACCEPTEX, LPFN_CONNECTEX, RIO_MSG_DEFER, RIO_MSG_DONT_NOTIFY,
    RIO_RQ, SD_SEND, SO_LINGER, SO_UPDATE_ACCEPT_CONTEXT, SO_UPDATE_CONNECT_CONTEXT, SOCK_STREAM, SOCKADDR, SOCKADDR_IN,
    SOCKET, SOCKET_ERROR, SOL_SOCKET, TCP_NODELAY, WSA_FLAG_OVERLAPPED, WSA_FLAG_REGISTERED_IO, WSAGetLastError,
    WSASocketW, bind, closesocket, getsockname, listen, setsockopt, shutdown,
};

use crate::driver::{
    OverlappedFuture, OverlappedOpState, RIO_INVALID_RQ, RioContext, RioOpFuture, RioOpState, RioShared, from_sockaddr_in,
    load_accept_ex, load_connect_ex, to_sockaddr_in,
};

#[expect(clippy::cast_possible_truncation, reason = "SOCKADDR_IN + 16 is 32 bytes")]
const ACCEPT_ADDR_SLOT: u32 = (size_of::<SOCKADDR_IN>() + 16) as u32;
const MAX_OUTSTANDING_RECV: u32 = 64;
const MAX_OUTSTANDING_SEND: u32 = 64;

struct RioSocketInner {
    socket: SOCKET,
    /// Per MSDN, `RIOReceive` and `RIOSend` on the same `RIO_RQ` must be serialized.
    rq: Mutex<RIO_RQ>,
    shared: Arc<RioShared>,
    _context: ContextHandle<RioContext>,
}

// SAFETY: `RIO_RQ` is synchronized under `Mutex`; `RioShared` is `Send + Sync`.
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
        // SAFETY: Owned Winsock RIO socket closed once when final handle drops.
        unsafe {
            closesocket(self.socket);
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

fn create_rq(shared: &RioShared, socket: SOCKET) -> io::Result<RIO_RQ> {
    let create_fn = shared
        .fns
        .0
        .RIOCreateRequestQueue
        .ok_or_else(|| io::Error::other("RIOCreateRequestQueue missing"))?;
    let cq = shared.cq_handle();
    // SAFETY: `socket` is a live RIO TCP socket and `cq` is a live `RIO_CQ` owned by `shared`.
    let rq = unsafe {
        create_fn(
            socket,
            MAX_OUTSTANDING_RECV,
            1,
            MAX_OUTSTANDING_SEND,
            1,
            cq,
            cq,
            ptr::null_mut(),
        )
    };
    if rq == RIO_INVALID_RQ {
        return Err(io::Error::last_os_error());
    }
    Ok(rq)
}

/// Native Winsock RIO async TCP listener (`AcceptEx` -> `RIOCreateRequestQueue`).
#[derive(Debug)]
pub struct RioTcpListener {
    socket: SOCKET,
    accept_ex: LPFN_ACCEPTEX,
    context: ContextHandle<RioContext>,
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
    /// Binds and listens on `addr`, returning a RIO-enabled TCP listener.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = RioContext::from_task(cx)?;
        Self::bind_with_context(context, addr)
    }

    /// Binds and listens on `addr` using an explicit [`ContextHandle<RioContext>`].
    pub fn bind_with_context(context: ContextHandle<RioContext>, addr: SocketAddr) -> io::Result<Self> {
        let shared = context.shared()?;
        let socket = create_rio_tcp_socket()?;
        let raw_addr = to_sockaddr_in(addr)?;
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
        if let Err(err) = shared.associate_overlapped(socket as HANDLE) {
            // SAFETY: Cleanup on IOCP associate error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        Ok(Self {
            socket,
            accept_ex,
            context,
        })
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        // SAFETY: `SOCKADDR_IN` is valid when zeroed.
        let mut raw: SOCKADDR_IN = unsafe { std::mem::zeroed() };
        let mut len = i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32");
        // SAFETY: Querying local address of live listener socket.
        if unsafe { getsockname(self.socket, (&raw mut raw).cast::<SOCKADDR>(), &raw mut len) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(from_sockaddr_in(&raw))
    }

    /// Accepts one incoming TCP connection and creates its Winsock `RIO_RQ`.
    pub async fn accept(&mut self) -> io::Result<RioTcpStream> {
        let accept_fn = self
            .accept_ex
            .ok_or_else(|| io::Error::other("AcceptEx function pointer unavailable"))?;
        let client_sock = create_rio_tcp_socket()?;
        let fut = {
            let mut addr_buf = BytesBuf::with_capacity((ACCEPT_ADDR_SLOT as usize) * 2);
            let addr_ptr = addr_buf.first_unfilled_slice().as_mut_ptr().cast::<u8>();
            let guard = addr_buf.extend_lifetime();
            let op = OverlappedOpState::new(Some(guard));
            let ov = Arc::into_raw(Arc::clone(&op))
                .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
                .cast_mut();
            let mut received: u32 = 0;
            // SAFETY: `addr_ptr` has `2 * ACCEPT_ADDR_SLOT` bytes pinned by `guard` inside `OverlappedOpState`.
            let ok = unsafe {
                accept_fn(
                    self.socket,
                    client_sock,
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
            OverlappedFuture::finish_submit(self.socket as HANDLE, op, ok != 0, received, err)
        };
        if let Err(e) = fut.await {
            // SAFETY: Closing unaccepted socket on failure.
            unsafe { closesocket(client_sock) };
            return Err(e);
        }

        let listen_sock = self.socket;
        // SAFETY: Standard `SO_UPDATE_ACCEPT_CONTEXT` call.
        if unsafe {
            setsockopt(
                client_sock,
                SOL_SOCKET,
                SO_UPDATE_ACCEPT_CONTEXT,
                (&raw const listen_sock).cast::<u8>(),
                i32::try_from(size_of::<SOCKET>()).expect("SOCKET size fits i32"),
            )
        } == SOCKET_ERROR
        {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup socket on setsockopt error.
            unsafe { closesocket(client_sock) };
            return Err(err);
        }

        let shared = Arc::clone(self.context.shared()?);
        let rq = match create_rq(&shared, client_sock) {
            Ok(rq) => rq,
            Err(e) => {
                // SAFETY: Cleanup socket on RQ error.
                unsafe { closesocket(client_sock) };
                return Err(e);
            }
        };

        Ok(RioTcpStream {
            inner: Arc::new(RioSocketInner {
                socket: client_sock,
                rq: Mutex::new(rq),
                shared,
                _context: self.context.clone(),
            }),
        })
    }
}

/// Native Winsock RIO async TCP stream.
#[derive(Debug)]
pub struct RioTcpStream {
    inner: Arc<RioSocketInner>,
}

/// Read half of a split [`RioTcpStream`].
#[derive(Debug)]
pub struct RioTcpReadHalf {
    inner: Arc<RioSocketInner>,
}

/// Write half of a split [`RioTcpStream`].
#[derive(Debug)]
pub struct RioTcpWriteHalf {
    inner: Arc<RioSocketInner>,
}

impl RioTcpStream {
    /// Connects asynchronously to `addr` via `ConnectEx` and creates its Winsock `RIO_RQ`.
    pub async fn connect(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = RioContext::from_task(cx)?;
        Self::connect_with_context(context, addr).await
    }

    /// Connects using an explicit [`ContextHandle<RioContext>`].
    pub async fn connect_with_context(context: ContextHandle<RioContext>, addr: SocketAddr) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let socket = create_rio_tcp_socket()?;
        let local_any = to_sockaddr_in(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))?;
        // SAFETY: Binding socket to `0.0.0.0:0` before `ConnectEx`.
        if unsafe {
            bind(
                socket,
                (&raw const local_any).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
            )
        } == SOCKET_ERROR
        {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on bind error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        let connect_ex: LPFN_CONNECTEX = match load_connect_ex(socket) {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: Cleanup on WSAIoctl error.
                unsafe { closesocket(socket) };
                return Err(e);
            }
        };
        if let Err(err) = shared.associate_overlapped(socket as HANDLE) {
            // SAFETY: Cleanup on associate error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        let connect_fn = connect_ex.ok_or_else(|| io::Error::other("ConnectEx function pointer unavailable"))?;
        let remote = to_sockaddr_in(addr)?;
        let fut = {
            let op = OverlappedOpState::new(None);
            let ov = Arc::into_raw(Arc::clone(&op))
                .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
                .cast_mut();
            let mut sent: u32 = 0;
            // SAFETY: Valid `SOCKADDR_IN` and IOCP-associated socket for `ConnectEx`.
            let ok = unsafe {
                connect_fn(
                    socket,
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
            OverlappedFuture::finish_submit(socket as HANDLE, op, ok != 0, sent, err)
        };
        if let Err(e) = fut.await {
            // SAFETY: Cleanup on connect error.
            unsafe { closesocket(socket) };
            return Err(e);
        }
        // SAFETY: Standard `SO_UPDATE_CONNECT_CONTEXT` after `ConnectEx`.
        if unsafe { setsockopt(socket, SOL_SOCKET, SO_UPDATE_CONNECT_CONTEXT, ptr::null(), 0) } == SOCKET_ERROR {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on setsockopt error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        let rq = match create_rq(&shared, socket) {
            Ok(rq) => rq,
            Err(e) => {
                // SAFETY: Cleanup on RQ error.
                unsafe { closesocket(socket) };
                return Err(e);
            }
        };
        Ok(Self {
            inner: Arc::new(RioSocketInner {
                socket,
                rq: Mutex::new(rq),
                shared,
                _context: context,
            }),
        })
    }

    /// Enables or disables `TCP_NODELAY`.
    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        let val: i32 = i32::from(nodelay);
        // SAFETY: Setting `TCP_NODELAY` on live RIO socket.
        if unsafe {
            setsockopt(
                self.inner.socket,
                IPPROTO_TCP,
                TCP_NODELAY,
                (&raw const val).cast::<u8>(),
                i32::try_from(size_of::<i32>()).expect("i32 fits i32"),
            )
        } == SOCKET_ERROR
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Sets `SO_LINGER { onoff: 1, linger: 0 }` (matching `ox-sdk` benchmarks).
    pub fn set_linger_zero(&self) -> io::Result<()> {
        let linger = LINGER { l_onoff: 1, l_linger: 0 };
        // SAFETY: Setting `SO_LINGER` on live RIO socket.
        if unsafe {
            setsockopt(
                self.inner.socket,
                SOL_SOCKET,
                SO_LINGER,
                (&raw const linger).cast::<u8>(),
                i32::try_from(size_of::<LINGER>()).expect("LINGER fits i32"),
            )
        } == SOCKET_ERROR
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Shuts down the write half (`SD_SEND`).
    pub fn shutdown_write(&self) -> io::Result<()> {
        // SAFETY: Standard Winsock half-close on live socket.
        if unsafe { shutdown(self.inner.socket, SD_SEND) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Splits into independent read and write halves.
    #[must_use]
    pub fn into_split(self) -> (RioTcpReadHalf, RioTcpWriteHalf) {
        (
            RioTcpReadHalf {
                inner: Arc::clone(&self.inner),
            },
            RioTcpWriteHalf { inner: self.inner },
        )
    }

    /// Converts the read side into a pipelined [`RioConcurrentReader`] keeping
    /// up to `in_flight` concurrent `RIOReceive` calls posted in the `RIO_RQ`.
    #[must_use]
    pub fn into_concurrent_reader(self, in_flight: usize) -> (RioConcurrentReader, RioTcpWriteHalf) {
        let (r, w) = self.into_split();
        (r.into_concurrent(in_flight), w)
    }
}

impl RioTcpReadHalf {
    /// Converts into a pipelined [`RioConcurrentReader`].
    #[must_use]
    pub fn into_concurrent(self, in_flight: usize) -> RioConcurrentReader {
        RioConcurrentReader::new(self.inner, in_flight.clamp(1, MAX_OUTSTANDING_RECV as usize))
    }
}

impl RioTcpWriteHalf {
    /// Shuts down the write half (`SD_SEND`).
    pub fn shutdown_write(&self) -> io::Result<()> {
        // SAFETY: Standard Winsock half-close on live socket.
        if unsafe { shutdown(self.inner.socket, SD_SEND) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn submit_rio_recv_buf<A: Allocator + Clone + Send + 'static>(
    inner: &RioSocketInner,
    buf: &mut BytesBuf<A>,
    max_len: usize,
) -> io::Result<RioOpFuture> {
    let (rio_buf, guard, locks) = inner.shared.prepare_recv_buf(buf, max_len)?;
    let recv_fn = inner
        .shared
        .fns
        .0
        .RIOReceive
        .ok_or_else(|| io::Error::other("RIOReceive missing"))?;
    let op = RioOpState::new(guard, locks);
    let ctx_ptr = Arc::into_raw(Arc::clone(&op)).cast::<c_void>().cast_mut();
    let ok = {
        let rq = inner.rq.lock();
        // SAFETY: `rio_buf` references a registered, exclusively locked slot pinned by `guard` inside `RioOpState`.
        unsafe { recv_fn(*rq, &raw const rio_buf, 1, 0, ctx_ptr) }
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        // SAFETY: Submission rejected; kernel will never dequeue `ctx_ptr`. Reclaim Arc.
        let _reclaimed = unsafe { Arc::from_raw(ctx_ptr.cast::<RioOpState>()) };
        return Err(err);
    }
    Ok(RioOpFuture::new(op))
}

async fn read_at_most_impl<A: Allocator + Clone + Send + 'static>(
    inner: &RioSocketInner,
    len: usize,
    mut into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if len == 0 {
        return Ok((0, into));
    }
    // Fast zero-copy path: empty buffer reserves directly from `PinnedSlabPool` via `reserve_in`,
    // or caller buffer already points into a registered slab slot!
    if let Ok(fut) = submit_rio_recv_buf(inner, &mut into, len) {
        let n = fut.await? as usize;
        // SAFETY: Kernel wrote `n` bytes directly into `into`'s registered slab slot.
        unsafe {
            into.advance(n);
        }
        return Ok((n, into));
    }

    // Fallback when caller supplied a pre-allocated unregistered `Global` buffer:
    // receive into a zero-alloc `RecvPool` slot and copy the received bytes into `into`.
    let mut staging = inner
        .shared
        .recv_pool
        .try_acquire_buf()
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "RIO pinned slab pool exhausted"))?;
    let want = len.min(staging.remaining_capacity());
    let fut = submit_rio_recv_buf(inner, &mut staging, want)?;
    let n = fut.await? as usize;
    // SAFETY: Kernel wrote `n` bytes into `staging`.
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
    let want = inner.shared.slab_pool.slot_size();
    read_at_most_impl(inner, want, into).await
}

async fn read_any_impl(inner: &RioSocketInner) -> io::Result<BytesBuf> {
    let mut buf = inner
        .shared
        .recv_pool
        .try_acquire_buf()
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "RIO pinned slab pool exhausted"))?;
    let cap = buf.remaining_capacity();
    let fut = submit_rio_recv_buf(inner, &mut buf, cap)?;
    let n = fut.await? as usize;
    // SAFETY: Kernel initialized `n` bytes in `buf`.
    unsafe {
        buf.advance(n);
    }
    Ok(buf)
}

async fn write_impl(inner: &RioSocketInner, mut data: BytesView) -> io::Result<()> {
    let send_fn = inner
        .shared
        .fns
        .0
        .RIOSend
        .ok_or_else(|| io::Error::other("RIOSend missing"))?;

    while !data.is_empty() {
        // Prepare up to 16 slices per RIO batch, deferring intermediate slices with
        // `RIO_MSG_DEFER | RIO_MSG_DONT_NOTIFY` and flushing on the last slice!
        let mut prepared = Vec::with_capacity(data.slices().len().min(16));
        let mut batch_bytes = 0usize;
        let max_slot = inner.shared.slab_pool.slot_size();
        for slice in data.slices() {
            if prepared.len() >= 16 {
                break;
            }
            if slice.is_empty() {
                continue;
            }
            let chunk = if slice.len() > max_slot { &slice[..max_slot] } else { slice };
            let (rio_buf, guard, locks) = inner.shared.prepare_send_slice(&data, chunk)?;
            batch_bytes += rio_buf.Length as usize;
            prepared.push((rio_buf, guard, locks));
            if chunk.len() < slice.len() {
                // Only part of this slice fit in one slab slot; flush batch and advance cleanly.
                break;
            }
        }
        if prepared.is_empty() {
            break;
        }

        let last_idx = prepared.len() - 1;
        let mut futures = Vec::with_capacity(prepared.len());
        {
            let rq = inner.rq.lock();
            for (idx, (rio_buf, guard, locks)) in prepared.into_iter().enumerate() {
                let flags = if idx == last_idx {
                    0
                } else {
                    RIO_MSG_DEFER | RIO_MSG_DONT_NOTIFY
                };
                let op = RioOpState::new(guard, locks);
                let ctx_ptr = Arc::into_raw(Arc::clone(&op)).cast::<c_void>().cast_mut();
                // SAFETY: `rio_buf` is registered, exclusively locked, and pinned by `guard` inside `RioOpState`.
                let ok = unsafe { send_fn(*rq, &raw const rio_buf, 1, flags, ctx_ptr) };
                if ok == 0 {
                    let err = io::Error::last_os_error();
                    // SAFETY: Rejected submission will never dequeue; reclaim Arc.
                    let _reclaimed = unsafe { Arc::from_raw(ctx_ptr.cast::<RioOpState>()) };
                    return Err(err);
                }
                futures.push(RioOpFuture::new(op));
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
        debug_assert!(sent_total <= batch_bytes);
        data.advance(sent_total);
    }
    Ok(())
}

impl Read for RioTcpStream {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_at_most_impl(&self.inner, len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_more_impl(&self.inner, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        read_any_impl(&self.inner).await
    }
}

impl Write for RioTcpStream {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        write_impl(&self.inner, data).await
    }
}

impl Read for RioTcpReadHalf {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_at_most_impl(&self.inner, len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_more_impl(&self.inner, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        read_any_impl(&self.inner).await
    }
}

impl Write for RioTcpWriteHalf {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        write_impl(&self.inner, data).await
    }
}

/// Pipelined Winsock RIO TCP reader keeping up to `target_in_flight` concurrent
/// `RIOReceive` calls posted in the kernel request queue simultaneously.
///
/// Mirrors `ox-sdk`'s `ConcurrentBufRead` (16 × 64 KiB = 1 MiB prefetch window)
/// for apples-to-apples `tcp_concurrent_read` benchmarking.
pub struct RioConcurrentReader {
    inner: Arc<RioSocketInner>,
    target_in_flight: usize,
    pending: VecDeque<(BytesBuf, RioOpFuture)>,
    eof: bool,
}

impl std::fmt::Debug for RioConcurrentReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RioConcurrentReader")
            .field("target_in_flight", &self.target_in_flight)
            .field("pending", &self.pending.len())
            .field("eof", &self.eof)
            .finish_non_exhaustive()
    }
}

impl RioConcurrentReader {
    fn new(inner: Arc<RioSocketInner>, target_in_flight: usize) -> Self {
        Self {
            inner,
            target_in_flight,
            pending: VecDeque::with_capacity(target_in_flight),
            eof: false,
        }
    }

    fn refill(&mut self) -> io::Result<()> {
        if self.eof {
            return Ok(());
        }
        while self.pending.len() < self.target_in_flight {
            let Some(mut buf) = self.inner.shared.recv_pool.try_acquire_buf() else {
                // Stop prefetching temporarily if slab pool is currently full; in-flight ops will return slots.
                break;
            };
            let cap = buf.remaining_capacity();
            let fut = submit_rio_recv_buf(&self.inner, &mut buf, cap)?;
            self.pending.push_back((buf, fut));
        }
        Ok(())
    }

    /// Reads the next chunk in stream order while keeping the RIO RQ pipeline full.
    pub async fn read_next(&mut self) -> io::Result<BytesBuf> {
        self.refill()?;
        let Some((mut buf, fut)) = self.pending.pop_front() else {
            return Ok(BytesBuf::new());
        };
        let n = fut.await? as usize;
        if n == 0 {
            self.eof = true;
            self.pending.clear();
            return Ok(BytesBuf::new());
        }
        // SAFETY: Kernel initialized `n` bytes in `buf`.
        unsafe {
            buf.advance(n);
        }
        self.refill()?;
        Ok(buf)
    }
}
