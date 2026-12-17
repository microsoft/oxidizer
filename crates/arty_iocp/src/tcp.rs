// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Win32 IOCP TCP listener, stream, zero-lock split halves, and
//! pipelined concurrent reader (`AcceptEx`, `ConnectEx`, `WSARecv`, vectored `WSASend`).

use std::alloc::Allocator;
use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::ptr;
use std::sync::Arc;

use arty::io::ContextHandle;
use arty::task::Context;
use arty_io_slab::RecvPool;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read, Write};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IPPROTO_TCP, LINGER, LPFN_ACCEPTEX, LPFN_CONNECTEX, SD_SEND, SO_LINGER, SO_UPDATE_ACCEPT_CONTEXT,
    SO_UPDATE_CONNECT_CONTEXT, SOCK_STREAM, SOCKADDR, SOCKADDR_IN, SOCKET, SOCKET_ERROR, SOL_SOCKET, TCP_NODELAY,
    WSA_FLAG_OVERLAPPED, WSABUF, WSAGetLastError, WSARecv, WSASend, WSASocketW, bind, closesocket, getsockname, listen,
    setsockopt, shutdown,
};

use crate::DEFAULT_READ_CHUNK_SIZE;
use crate::driver::{
    IocpContext, IocpOpFuture, OpState, finish_submit, from_sockaddr_in, load_accept_ex, load_connect_ex, to_sockaddr_in,
};

#[expect(clippy::cast_possible_truncation, reason = "SOCKADDR_IN + 16 is 32 bytes")]
const ACCEPT_ADDR_SLOT: u32 = (size_of::<SOCKADDR_IN>() + 16) as u32;

#[derive(Debug)]
struct OwnedSocket {
    raw: SOCKET,
    _context: ContextHandle<IocpContext>,
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        // SAFETY: Owned Winsock socket closed once when final handle drops.
        unsafe {
            closesocket(self.raw);
        }
    }
}

fn create_tcp_socket() -> io::Result<SOCKET> {
    // SAFETY: Creating an overlapped IPv4 TCP socket after `WSAStartup`.
    let s = unsafe {
        WSASocketW(
            i32::from(AF_INET),
            SOCK_STREAM,
            IPPROTO_TCP,
            ptr::null(),
            0,
            WSA_FLAG_OVERLAPPED,
        )
    };
    if s == !0usize {
        return Err(io::Error::last_os_error());
    }
    Ok(s)
}

/// Native Win32 IOCP async TCP listener (`AcceptEx`).
#[derive(Debug)]
pub struct IocpTcpListener {
    socket: SOCKET,
    accept_ex: LPFN_ACCEPTEX,
    context: ContextHandle<IocpContext>,
    recv_pool: Option<RecvPool>,
}

impl Drop for IocpTcpListener {
    fn drop(&mut self) {
        // SAFETY: Listener owns its Winsock socket exclusively.
        unsafe {
            closesocket(self.socket);
        }
    }
}

impl IocpTcpListener {
    /// Binds and listens on `addr`, associating the listener socket with Arty's IOCP driver.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = IocpContext::from_task(cx)?;
        let socket = create_tcp_socket()?;
        let raw_addr = to_sockaddr_in(addr)?;
        // SAFETY: Valid `SOCKADDR_IN` for newly created listener socket.
        let rc = unsafe {
            bind(
                socket,
                (&raw const raw_addr).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
            )
        };
        if rc == SOCKET_ERROR {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on bind error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        // SAFETY: Putting bound socket into listening state with backlog 1024.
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
        if let Err(err) = context.associate(socket as HANDLE) {
            // SAFETY: Cleanup on IOCP association error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        Ok(Self {
            socket,
            accept_ex,
            context,
            recv_pool: None,
        })
    }

    /// Attaches a zero-allocation [`RecvPool`] inherited by accepted streams.
    #[must_use]
    pub fn with_recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        // SAFETY: `SOCKADDR_IN` is a plain POD WinSock struct valid when zeroed.
        let mut raw: SOCKADDR_IN = unsafe { std::mem::zeroed() };
        let mut len = i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32");
        // SAFETY: Valid `SOCKADDR_IN` output for live listener socket.
        if unsafe { getsockname(self.socket, (&raw mut raw).cast::<SOCKADDR>(), &raw mut len) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(from_sockaddr_in(&raw))
    }

    /// Accepts one incoming TCP connection using `AcceptEx`.
    pub async fn accept(&mut self) -> io::Result<IocpTcpStream> {
        let accept_fn = self
            .accept_ex
            .ok_or_else(|| io::Error::other("AcceptEx function pointer unavailable"))?;
        let client_sock = create_tcp_socket()?;
        // Allocate address scratch buffer in a `BytesBuf` so its `MemoryGuard` keeps it
        // pinned across `CancelIoEx` if this accept future is cancelled mid-flight!
        let addr_buf_len = (ACCEPT_ADDR_SLOT as usize) * 2;
        let mut addr_buf = BytesBuf::with_capacity(addr_buf_len);
        let addr_ptr = addr_buf.first_unfilled_slice().as_mut_ptr().cast::<u8>();
        let guard = addr_buf.extend_lifetime();

        let op = OpState::new(0, Some(guard));
        let ov = Arc::into_raw(Arc::clone(&op))
            .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
            .cast_mut();
        let mut received: u32 = 0;

        // SAFETY: `addr_ptr` has `2 * ACCEPT_ADDR_SLOT` writable bytes pinned by `guard` inside `OpState`.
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
            // SAFETY: Thread-local Winsock error immediately after `AcceptEx`.
            unsafe { WSAGetLastError() }
        };
        let fut = finish_submit(self.socket as HANDLE, op, ok != 0, received, err);
        if let Err(e) = fut.await {
            // SAFETY: Closing unaccepted socket after failure.
            unsafe { closesocket(client_sock) };
            return Err(e);
        }

        // Update accept context so `shutdown`, `getpeername`, etc. work on accepted socket.
        let listen_sock = self.socket;
        // SAFETY: Standard `SO_UPDATE_ACCEPT_CONTEXT` call with listener `SOCKET` value.
        let rc = unsafe {
            setsockopt(
                client_sock,
                SOL_SOCKET,
                SO_UPDATE_ACCEPT_CONTEXT,
                (&raw const listen_sock).cast::<u8>(),
                i32::try_from(size_of::<SOCKET>()).expect("SOCKET size fits i32"),
            )
        };
        if rc == SOCKET_ERROR {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup socket on setsockopt error.
            unsafe { closesocket(client_sock) };
            return Err(err);
        }
        if let Err(err) = self.context.associate(client_sock as HANDLE) {
            // SAFETY: Cleanup socket on IOCP association error.
            unsafe { closesocket(client_sock) };
            return Err(err);
        }

        Ok(IocpTcpStream {
            socket: Arc::new(OwnedSocket {
                raw: client_sock,
                _context: self.context.clone(),
            }),
            recv_pool: self.recv_pool.clone(),
        })
    }
}

/// Native Win32 IOCP async TCP stream.
#[derive(Debug)]
pub struct IocpTcpStream {
    socket: Arc<OwnedSocket>,
    recv_pool: Option<RecvPool>,
}

/// Zero-lock read half of a split [`IocpTcpStream`].
#[derive(Debug)]
pub struct IocpTcpReadHalf {
    socket: Arc<OwnedSocket>,
    recv_pool: Option<RecvPool>,
}

/// Zero-lock write half of a split [`IocpTcpStream`].
#[derive(Debug)]
pub struct IocpTcpWriteHalf {
    socket: Arc<OwnedSocket>,
}

impl IocpTcpStream {
    /// Connects asynchronously to `addr` using `ConnectEx`.
    pub async fn connect(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = IocpContext::from_task(cx)?;
        let socket = create_tcp_socket()?;
        // `ConnectEx` requires the socket to be bound to a local ephemeral address first.
        let local_any = to_sockaddr_in(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)))?;
        // SAFETY: Binding newly created socket to `0.0.0.0:0` before `ConnectEx`.
        if unsafe {
            bind(
                socket,
                (&raw const local_any).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
            )
        } == SOCKET_ERROR
        {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on bind failure.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        let connect_ex: LPFN_CONNECTEX = match load_connect_ex(socket) {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: Cleanup on WSAIoctl failure.
                unsafe { closesocket(socket) };
                return Err(e);
            }
        };
        if let Err(err) = context.associate(socket as HANDLE) {
            // SAFETY: Cleanup on IOCP association failure.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        let connect_fn = connect_ex.ok_or_else(|| io::Error::other("ConnectEx function pointer unavailable"))?;
        let remote = to_sockaddr_in(addr)?;
        let op = OpState::new(0, None);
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
            // SAFETY: Reading thread-local Winsock error immediately after `ConnectEx`.
            unsafe { WSAGetLastError() }
        };
        if let Err(e) = finish_submit(socket as HANDLE, op, ok != 0, sent, err).await {
            // SAFETY: Cleanup on ConnectEx failure.
            unsafe { closesocket(socket) };
            return Err(e);
        }
        // SAFETY: Standard `SO_UPDATE_CONNECT_CONTEXT` after `ConnectEx` succeeds.
        if unsafe { setsockopt(socket, SOL_SOCKET, SO_UPDATE_CONNECT_CONTEXT, ptr::null(), 0) } == SOCKET_ERROR {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup on setsockopt failure.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        Ok(Self {
            socket: Arc::new(OwnedSocket {
                raw: socket,
                _context: context,
            }),
            recv_pool: None,
        })
    }

    /// Attaches a zero-allocation [`RecvPool`] used by [`Read::read_any`] and [`into_concurrent_reader`](Self::into_concurrent_reader).
    #[must_use]
    pub fn with_recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Enables or disables `TCP_NODELAY`.
    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        let val: i32 = i32::from(nodelay);
        // SAFETY: Setting `TCP_NODELAY` on live socket.
        if unsafe {
            setsockopt(
                self.socket.raw,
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

    /// Sets `SO_LINGER { onoff: 1, linger: 0 }` (matching `ox-sdk`'s benchmark
    /// `disable_graceful_shutdown_initiation()` to avoid `TIME_WAIT` exhaustion).
    pub fn set_linger_zero(&self) -> io::Result<()> {
        let linger = LINGER { l_onoff: 1, l_linger: 0 };
        // SAFETY: Setting `SO_LINGER` on live socket.
        if unsafe {
            setsockopt(
                self.socket.raw,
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
        if unsafe { shutdown(self.socket.raw, SD_SEND) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Splits into independent full-duplex zero-lock read and write halves.
    #[must_use]
    pub fn into_split(self) -> (IocpTcpReadHalf, IocpTcpWriteHalf) {
        (
            IocpTcpReadHalf {
                socket: Arc::clone(&self.socket),
                recv_pool: self.recv_pool,
            },
            IocpTcpWriteHalf { socket: self.socket },
        )
    }

    /// Converts this stream's read side into a pipelined [`IocpConcurrentReader`]
    /// keeping up to `in_flight` concurrent `WSARecv` calls posted in the kernel
    /// simultaneously (matching `ox-sdk`'s `ConcurrentBufRead` prefetch design).
    #[must_use]
    pub fn into_concurrent_reader(self, in_flight: usize, chunk_size: usize) -> (IocpConcurrentReader, IocpTcpWriteHalf) {
        let (r, w) = self.into_split();
        (r.into_concurrent(in_flight, chunk_size), w)
    }
}

impl IocpTcpReadHalf {
    /// Converts this read half into a pipelined [`IocpConcurrentReader`] keeping
    /// up to `in_flight` concurrent `WSARecv` operations posted simultaneously.
    #[must_use]
    pub fn into_concurrent(self, in_flight: usize, chunk_size: usize) -> IocpConcurrentReader {
        IocpConcurrentReader::new(self.socket, self.recv_pool, in_flight.max(1), chunk_size.max(1024))
    }
}

impl IocpTcpWriteHalf {
    /// Shuts down the write half (`SD_SEND`).
    pub fn shutdown_write(&self) -> io::Result<()> {
        // SAFETY: Standard Winsock half-close on live socket.
        if unsafe { shutdown(self.socket.raw, SD_SEND) } == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn submit_wsarecv<A: Allocator + Clone + Send + 'static>(
    socket: SOCKET,
    buf: &mut BytesBuf<A>,
    max_len: usize,
) -> IocpOpFuture {
    let (ptr, cap) = {
        let unfilled = buf.first_unfilled_slice();
        (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(max_len))
    };
    let guard = buf.extend_lifetime();
    let mut wsa_buf = WSABUF {
        len: u32::try_from(cap).unwrap_or(u32::MAX),
        buf: ptr,
    };
    let mut flags: u32 = 0;
    let mut recvd: u32 = 0;
    let op = OpState::new(0, Some(guard));
    let ov = Arc::into_raw(Arc::clone(&op))
        .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
        .cast_mut();
    // SAFETY: `wsa_buf` points directly into `buf`'s `MaybeUninit` unfilled slice
    // (zero zero-init!), pinned by `guard` inside `OpState` until IOCP completion.
    let rc = unsafe { WSARecv(socket, &raw mut wsa_buf, 1, &raw mut recvd, &raw mut flags, ov, None) };
    let err = if rc == 0 {
        0
    } else {
        // SAFETY: Reading thread-local Winsock error immediately after `WSARecv`.
        unsafe { WSAGetLastError() }
    };
    finish_submit(socket as HANDLE, op, rc == 0, recvd, err)
}

async fn read_at_most_impl<A: Allocator + Clone + Send + 'static>(
    socket: SOCKET,
    len: usize,
    mut into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if len == 0 {
        return Ok((0, into));
    }
    if into.remaining_capacity() == 0 {
        into.reserve(len);
    }
    let n = submit_wsarecv(socket, &mut into, len).await? as usize;
    // SAFETY: Kernel initialized `n` bytes in `into`'s first unfilled slice.
    unsafe {
        into.advance(n);
    }
    Ok((n, into))
}

async fn read_more_impl<A: Allocator + Clone + Send + 'static>(
    socket: SOCKET,
    mut into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if into.remaining_capacity() == 0 {
        into.reserve(DEFAULT_READ_CHUNK_SIZE);
    }
    let cap = into.first_unfilled_slice().len();
    read_at_most_impl(socket, cap, into).await
}

async fn read_any_impl(socket: SOCKET, recv_pool: Option<&RecvPool>) -> io::Result<BytesBuf> {
    let buf = match recv_pool {
        Some(pool) => pool.acquire_buf_or_global(),
        None => BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE),
    };
    let (_, buf) = read_more_impl(socket, buf).await?;
    Ok(buf)
}

fn submit_wsasend(socket: SOCKET, data: &BytesView) -> Option<IocpOpFuture> {
    let mut bufs = [WSABUF {
        len: 0,
        buf: ptr::null_mut(),
    }; 16];
    let mut count = 0;
    for slice in data.slices() {
        if count == bufs.len() {
            break;
        }
        if !slice.is_empty() {
            bufs[count] = WSABUF {
                len: u32::try_from(slice.len()).unwrap_or(u32::MAX),
                buf: slice.as_ptr().cast_mut(),
            };
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    let guard = data.extend_lifetime();
    let op = OpState::new(0, Some(guard));
    let ov = Arc::into_raw(Arc::clone(&op))
        .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
        .cast_mut();
    let mut sent: u32 = 0;
    // SAFETY: `bufs[..count]` point into immutable `data` slices pinned by `guard` inside `OpState`.
    let rc = unsafe {
        WSASend(
            socket,
            bufs.as_ptr(),
            u32::try_from(count).expect("<= 16"),
            &raw mut sent,
            0,
            ov,
            None,
        )
    };
    let err = if rc == 0 {
        0
    } else {
        // SAFETY: Reading thread-local Winsock error immediately after `WSASend`.
        unsafe { WSAGetLastError() }
    };
    Some(finish_submit(socket as HANDLE, op, rc == 0, sent, err))
}

async fn write_impl(socket: SOCKET, mut data: BytesView) -> io::Result<()> {
    while !data.is_empty() {
        let Some(fut) = submit_wsasend(socket, &data) else {
            break;
        };
        let n = fut.await? as usize;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "WSASend returned 0 bytes"));
        }
        data.advance(n);
    }
    Ok(())
}

impl Read for IocpTcpStream {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_at_most_impl(self.socket.raw, len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_more_impl(self.socket.raw, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        read_any_impl(self.socket.raw, self.recv_pool.as_ref()).await
    }
}

impl Write for IocpTcpStream {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        write_impl(self.socket.raw, data).await
    }
}

impl Read for IocpTcpReadHalf {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_at_most_impl(self.socket.raw, len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_more_impl(self.socket.raw, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        read_any_impl(self.socket.raw, self.recv_pool.as_ref()).await
    }
}

impl Write for IocpTcpWriteHalf {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        write_impl(self.socket.raw, data).await
    }
}

/// Pipelined IOCP TCP reader that keeps up to `target_in_flight` concurrent
/// `WSARecv` calls posted in the kernel simultaneously, returning completed
/// buffers strictly in TCP stream FIFO order.
///
/// Mirrors `ox-sdk`'s `ConcurrentBufRead` (16 × 64 KiB = 1 MiB prefetch window)
/// so we can compare `tcp_concurrent_read` apples-to-apples!
pub struct IocpConcurrentReader {
    socket: Arc<OwnedSocket>,
    recv_pool: Option<RecvPool>,
    target_in_flight: usize,
    chunk_size: usize,
    pending: VecDeque<(BytesBuf, IocpOpFuture)>,
    eof: bool,
}

impl std::fmt::Debug for IocpConcurrentReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IocpConcurrentReader")
            .field("target_in_flight", &self.target_in_flight)
            .field("chunk_size", &self.chunk_size)
            .field("pending", &self.pending.len())
            .field("eof", &self.eof)
            .finish_non_exhaustive()
    }
}

impl IocpConcurrentReader {
    fn new(socket: Arc<OwnedSocket>, recv_pool: Option<RecvPool>, target_in_flight: usize, chunk_size: usize) -> Self {
        Self {
            socket,
            recv_pool,
            target_in_flight,
            chunk_size,
            pending: VecDeque::with_capacity(target_in_flight),
            eof: false,
        }
    }

    fn refill(&mut self) {
        if self.eof {
            return;
        }
        while self.pending.len() < self.target_in_flight {
            let mut buf = match &self.recv_pool {
                Some(pool) => pool.acquire_buf_or_global(),
                None => BytesBuf::with_capacity(self.chunk_size),
            };
            let cap = buf.first_unfilled_slice().len().min(self.chunk_size);
            let fut = submit_wsarecv(self.socket.raw, &mut buf, cap);
            self.pending.push_back((buf, fut));
        }
    }

    /// Reads the next chunk in stream order while refilling the kernel prefetch pipeline.
    pub async fn read_next(&mut self) -> io::Result<BytesBuf> {
        self.refill();
        let Some((mut buf, fut)) = self.pending.pop_front() else {
            return Ok(BytesBuf::new());
        };
        let n = fut.await? as usize;
        if n == 0 {
            self.eof = true;
            // Dropping remaining queued futures triggers `CancelIoEx` safely with `MemoryGuard`.
            self.pending.clear();
            return Ok(BytesBuf::new());
        }
        // SAFETY: Kernel initialized `n` bytes in `buf`.
        unsafe {
            buf.advance(n);
        }
        self.refill();
        Ok(buf)
    }
}
