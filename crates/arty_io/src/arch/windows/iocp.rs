// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Win32 IOCP TCP, UDP, and File (buffered + `NO_BUFFERING` 4 KiB DMA)
//! endpoints hosted on the unified [`WindowsIoContext`].

use std::alloc::Allocator;
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::sync::Arc;
use std::{io, ptr};

use arty::io::ContextHandle;
use bytesbuf::raw::MemoryGuard;
use bytesbuf::{BytesBuf, BytesView};
use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IPPROTO_TCP, IPPROTO_UDP, LINGER, LPFN_ACCEPTEX, LPFN_CONNECTEX, SD_SEND, SO_LINGER, SO_UPDATE_ACCEPT_CONTEXT,
    SO_UPDATE_CONNECT_CONTEXT, SOCK_DGRAM, SOCK_STREAM, SOCKADDR, SOCKADDR_IN, SOCKET, SOCKET_ERROR, SOL_SOCKET, TCP_NODELAY,
    WSA_FLAG_OVERLAPPED, WSABUF, WSAGetLastError, WSARecv, WSARecvFrom, WSASend, WSASendTo, WSASocketW, bind, closesocket, getpeername,
    getsockname, listen, setsockopt, shutdown,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_ALWAYS, OPEN_EXISTING, ReadFile, TRUNCATE_EXISTING, WriteFile,
};

use super::{
    IocpOpFuture, OpState, WinShared, WindowsIoContext, finish_submit, from_sockaddr_in, load_accept_ex, load_connect_ex, to_sockaddr_in,
};
use crate::config_impl::DEFAULT_READ_CHUNK_SIZE;
use crate::slab::RecvPool;

#[expect(clippy::cast_possible_truncation, reason = "SOCKADDR_IN + 16 is 32 bytes")]
const ACCEPT_ADDR_SLOT: u32 = (size_of::<SOCKADDR_IN>() + 16) as u32;
const DMA_ALIGN: usize = 4096;

#[derive(Debug)]
struct OwnedSocket {
    raw: SOCKET,
    shared: Arc<WinShared>,
    _context: ContextHandle<WindowsIoContext>,
}

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        // SAFETY: Owned Winsock socket closed once on final handle drop.
        unsafe {
            closesocket(self.raw);
        }
    }
}

fn create_tcp_socket() -> io::Result<SOCKET> {
    // SAFETY: Creating overlapped IPv4 TCP socket after `WSAStartup`.
    let s = unsafe { WSASocketW(i32::from(AF_INET), SOCK_STREAM, IPPROTO_TCP, ptr::null(), 0, WSA_FLAG_OVERLAPPED) };
    if s == !0usize {
        return Err(io::Error::last_os_error());
    }
    Ok(s)
}

#[derive(Debug)]
pub(crate) struct IocpTcpListener {
    socket: SOCKET,
    accept_ex: LPFN_ACCEPTEX,
    context: ContextHandle<WindowsIoContext>,
    shared: Arc<WinShared>,
    recv_pool: Option<RecvPool>,
}

impl Drop for IocpTcpListener {
    fn drop(&mut self) {
        // SAFETY: Owned listener socket closed once.
        unsafe {
            closesocket(self.socket);
        }
    }
}

impl IocpTcpListener {
    pub(crate) fn bind(context: ContextHandle<WindowsIoContext>, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let raw_addr = to_sockaddr_in(addr)?;
        let socket = create_tcp_socket()?;
        // SAFETY: Valid `SOCKADDR_IN` for fresh listener socket.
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
            shared,
            recv_pool,
        })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.socket)
    }

    pub(crate) async fn accept(&mut self) -> io::Result<(IocpTcpStream, SocketAddr)> {
        let accept_fn = self
            .accept_ex
            .ok_or_else(|| io::Error::other("AcceptEx function pointer unavailable"))?;
        let client_sock = super::SocketGuard::new(create_tcp_socket()?);
        let fut = {
            let mut addr_buf = BytesBuf::with_capacity((ACCEPT_ADDR_SLOT as usize) * 2);
            let addr_ptr = addr_buf.first_unfilled_slice().as_mut_ptr().cast::<u8>();
            self.shared.try_begin_op()?;
            let op = OpState::acquire(0);
            let ov = OpState::overlapped_ptr(op);
            let mut received: u32 = 0;
            // SAFETY: `addr_ptr` has `2 * ACCEPT_ADDR_SLOT` writable bytes pinned by `addr_buf` (and `guard_fn` if async).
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
            finish_submit(&self.shared.submit_state, self.socket as HANDLE, op, ok != 0, received, err, || {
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
        self.shared.associate(client_sock.raw() as HANDLE)?;
        let peer = socket_peer_addr(client_sock.raw())?;
        let recv_pool = self.recv_pool.clone().or_else(|| Some(self.shared.recv_pool.clone()));
        Ok((
            IocpTcpStream {
                socket: Arc::new(OwnedSocket {
                    raw: client_sock.into_raw(),
                    shared: Arc::clone(&self.shared),
                    _context: self.context.clone(),
                }),
                recv_pool,
            },
            peer,
        ))
    }
}

#[derive(Debug)]
pub(crate) struct IocpTcpStream {
    socket: Arc<OwnedSocket>,
    recv_pool: Option<RecvPool>,
}

#[derive(Debug)]
pub(crate) struct IocpTcpReadHalf {
    socket: Arc<OwnedSocket>,
    recv_pool: Option<RecvPool>,
}

#[derive(Debug)]
pub(crate) struct IocpTcpWriteHalf {
    socket: Arc<OwnedSocket>,
}

impl IocpTcpStream {
    pub(crate) async fn connect(
        context: ContextHandle<WindowsIoContext>,
        addr: SocketAddr,
        recv_pool: Option<RecvPool>,
    ) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let socket = super::SocketGuard::new(create_tcp_socket()?);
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
        let recv_pool = recv_pool.or_else(|| Some(shared.recv_pool.clone()));
        Ok(Self {
            socket: Arc::new(OwnedSocket {
                raw: socket.into_raw(),
                shared,
                _context: context,
            }),
            recv_pool,
        })
    }

    pub(crate) fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        socket_set_nodelay(self.socket.raw, nodelay)
    }

    pub(crate) fn set_linger_zero(&self) -> io::Result<()> {
        socket_set_linger_zero(self.socket.raw)
    }

    pub(crate) fn peer_addr(&self) -> io::Result<SocketAddr> {
        socket_peer_addr(self.socket.raw)
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.socket.raw)
    }

    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        socket_shutdown_write(self.socket.raw)
    }

    pub(crate) async fn shutdown(&self) -> io::Result<()> {
        super::disconnect_ex_socket(&self.socket.shared.submit_state, self.socket.raw).await
    }

    pub(crate) fn into_split(self) -> (IocpTcpReadHalf, IocpTcpWriteHalf) {
        (
            IocpTcpReadHalf {
                socket: Arc::clone(&self.socket),
                recv_pool: self.recv_pool,
            },
            IocpTcpWriteHalf { socket: self.socket },
        )
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(&self.socket.shared, self.socket.raw, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(&self.socket.shared, self.socket.raw, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        read_any_impl(&self.socket.shared, self.socket.raw, self.recv_pool.as_ref()).await
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.socket.shared.tx_allocator()
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(&self.socket.shared, self.socket.raw, data).await
    }
}

impl IocpTcpReadHalf {
    pub(crate) fn into_concurrent(self, in_flight: usize, chunk_size: usize) -> IocpConcurrentReader {
        IocpConcurrentReader {
            socket: self.socket,
            recv_pool: self.recv_pool,
            target_in_flight: in_flight.max(1),
            chunk_size: chunk_size.max(1024),
            pending: VecDeque::with_capacity(in_flight.max(1)),
            eof: false,
        }
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(&self.socket.shared, self.socket.raw, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(&self.socket.shared, self.socket.raw, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        read_any_impl(&self.socket.shared, self.socket.raw, self.recv_pool.as_ref()).await
    }
}

impl IocpTcpWriteHalf {
    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        socket_shutdown_write(self.socket.raw)
    }

    pub(crate) async fn shutdown(&self) -> io::Result<()> {
        super::disconnect_ex_socket(&self.socket.shared.submit_state, self.socket.raw).await
    }

    #[inline]
    pub(crate) fn tx_allocator(&self) -> bytesbuf::alloc::BufferAllocator {
        self.socket.shared.tx_allocator()
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(&self.socket.shared, self.socket.raw, data).await
    }
}

pub(crate) struct IocpConcurrentReader {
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
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl IocpConcurrentReader {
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
            let fut = submit_wsarecv(&self.socket.shared, self.socket.raw, &mut buf, cap);
            self.pending.push_back((buf, fut));
        }
    }

    pub(crate) async fn read_next(&mut self) -> io::Result<BytesBuf> {
        if self.eof {
            return Ok(BytesBuf::new());
        }
        self.refill();
        if self.pending.is_empty() {
            return Ok(BytesBuf::new());
        }
        // Poll the front entry IN PLACE so canceling or dropping this future leaves the
        // in-flight `WSARecv` and its buffer intact at the head of `self.pending`.
        let res = {
            let front = self.pending.front_mut().expect("pending ensured non-empty above");
            (&mut front.1).await
        };
        // Remove the front entry immediately after completion (Ok or Err) so a consumed
        // future is never polled again.
        let (mut buf, _) = self.pending.pop_front().expect("front checked Some above");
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
        self.refill();
        Ok(buf)
    }
}

fn submit_wsarecv<A: Allocator + Clone + Send + 'static>(
    shared: &WinShared,
    socket: SOCKET,
    buf: &mut BytesBuf<A>,
    max_len: usize,
) -> IocpOpFuture {
    if let Err(err) = shared.try_begin_op() {
        return IocpOpFuture::ready(Err(err));
    }
    let (ptr, cap) = {
        let unfilled = buf.first_unfilled_slice();
        (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(max_len))
    };
    let mut wsa_buf = WSABUF {
        len: u32::try_from(cap).unwrap_or(u32::MAX),
        buf: ptr,
    };
    let mut flags: u32 = 0;
    let mut recvd: u32 = 0;
    let op = OpState::acquire(0);
    let ov = OpState::overlapped_ptr(op);
    // SAFETY: `wsa_buf` points directly into `buf`'s unfilled slice (kept alive by stack borrow and `guard_fn` if async).
    let rc = unsafe { WSARecv(socket, &raw mut wsa_buf, 1, &raw mut recvd, &raw mut flags, ov, None) };
    let err = if rc == 0 {
        0
    } else {
        // SAFETY: Reading Winsock error immediately after `WSARecv`.
        unsafe { WSAGetLastError() }
    };
    finish_submit(&shared.submit_state, socket as HANDLE, op, rc == 0, recvd, err, || {
        Some(buf.extend_lifetime())
    })
}

async fn read_at_most_impl<A: Allocator + Clone + Send + 'static>(
    shared: &WinShared,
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
    let n = match submit_wsarecv(shared, socket, &mut into, len).try_into_ready() {
        Ok(res) => res? as usize,
        Err(pending) => pending.await? as usize,
    };
    // SAFETY: Kernel initialized `n` bytes in `into`.
    unsafe {
        into.advance(n);
    }
    Ok((n, into))
}

async fn read_more_impl<A: Allocator + Clone + Send + 'static>(
    shared: &WinShared,
    socket: SOCKET,
    mut into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if into.remaining_capacity() == 0 {
        into.reserve(DEFAULT_READ_CHUNK_SIZE);
    }
    let cap = into.first_unfilled_slice().len();
    read_at_most_impl(shared, socket, cap, into).await
}

async fn read_any_impl(shared: &WinShared, socket: SOCKET, recv_pool: Option<&RecvPool>) -> io::Result<BytesBuf> {
    let buf = match recv_pool {
        Some(pool) => pool.acquire_buf_or_global(),
        None => BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE),
    };
    let (_, buf) = read_more_impl(shared, socket, buf).await?;
    Ok(buf)
}

#[inline]
fn submit_wsasend(shared: &WinShared, socket: SOCKET, data: &BytesView) -> Option<IocpOpFuture> {
    if data.is_empty() {
        return None;
    }
    if let Err(err) = shared.try_begin_op() {
        return Some(IocpOpFuture::ready(Err(err)));
    }
    if data.slices().len() == 1 {
        let slice = data.first_slice();
        let wsa_buf = WSABUF {
            len: u32::try_from(slice.len()).unwrap_or(u32::MAX),
            buf: slice.as_ptr().cast_mut(),
        };
        let op = OpState::acquire(0);
        let ov = OpState::overlapped_ptr(op);
        let mut sent: u32 = 0;
        // SAFETY: `wsa_buf` points into immutable `data` slice (kept alive by stack borrow and `guard_fn` if async).
        let rc = unsafe { WSASend(socket, &raw const wsa_buf, 1, &raw mut sent, 0, ov, None) };
        let err = if rc == 0 {
            0
        } else {
            // SAFETY: Reading Winsock error immediately after `WSASend`.
            unsafe { WSAGetLastError() }
        };
        return Some(finish_submit(
            &shared.submit_state,
            socket as HANDLE,
            op,
            rc == 0,
            sent,
            err,
            || Some(data.extend_lifetime()),
        ));
    }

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
        shared.end_op();
        return None;
    }
    let op = OpState::acquire(0);
    let ov = OpState::overlapped_ptr(op);
    let mut sent: u32 = 0;
    // SAFETY: `bufs[..count]` point into immutable `data` slices (kept alive by stack borrow and `guard_fn` if async).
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
        // SAFETY: Reading Winsock error immediately after `WSASend`.
        unsafe { WSAGetLastError() }
    };
    Some(finish_submit(
        &shared.submit_state,
        socket as HANDLE,
        op,
        rc == 0,
        sent,
        err,
        || Some(data.extend_lifetime()),
    ))
}

async fn write_impl(shared: &WinShared, socket: SOCKET, mut data: BytesView) -> io::Result<()> {
    while !data.is_empty() {
        let Some(fut) = submit_wsasend(shared, socket, &data) else {
            break;
        };
        let n = match fut.try_into_ready() {
            Ok(res) => res? as usize,
            Err(pending) => pending.await? as usize,
        };
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "WSASend returned 0 bytes"));
        }
        data.advance(n);
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct IocpUdpSocket {
    socket: SOCKET,
    recv_pool: RecvPool,
    shared: Arc<WinShared>,
    _context: ContextHandle<WindowsIoContext>,
}

impl Drop for IocpUdpSocket {
    fn drop(&mut self) {
        // SAFETY: Owned UDP socket closed once on drop.
        unsafe {
            closesocket(self.socket);
        }
    }
}

impl IocpUdpSocket {
    pub(crate) fn bind(context: ContextHandle<WindowsIoContext>, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let raw_addr = to_sockaddr_in(addr)?;
        // SAFETY: Creating overlapped IPv4 UDP socket.
        let socket = unsafe { WSASocketW(i32::from(AF_INET), SOCK_DGRAM, IPPROTO_UDP, ptr::null(), 0, WSA_FLAG_OVERLAPPED) };
        if socket == !0usize {
            return Err(io::Error::last_os_error());
        }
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
        if let Err(err) = shared.associate(socket as HANDLE) {
            // SAFETY: Cleanup on IOCP associate error.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        Ok(Self {
            socket,
            recv_pool: recv_pool.unwrap_or_else(|| shared.recv_pool.clone()),
            shared,
            _context: context,
        })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        socket_local_addr(self.socket)
    }

    fn submit_send_to(&self, data: &BytesView, target: SocketAddr) -> io::Result<IocpOpFuture> {
        let target_raw = to_sockaddr_in(target)?;
        let owned_flat;
        let view_ref: &BytesView = if data.slices().len() > 16 {
            let mut flat = BytesBuf::with_capacity(data.len());
            for slice in data.slices() {
                flat.put_slice(slice);
            }
            owned_flat = flat.into_view();
            &owned_flat
        } else {
            data
        };
        let mut bufs = [WSABUF {
            len: 0,
            buf: ptr::null_mut(),
        }; 16];
        let mut count = 0;
        for slice in view_ref.slices() {
            if !slice.is_empty() {
                bufs[count] = WSABUF {
                    len: u32::try_from(slice.len()).unwrap_or(u32::MAX),
                    buf: slice.as_ptr().cast_mut(),
                };
                count += 1;
            }
        }
        self.shared.try_begin_op()?;
        let op = OpState::acquire(0);
        let ov = OpState::overlapped_ptr(op);
        let mut sent: u32 = 0;
        // SAFETY: `bufs` points into `view_ref` (kept alive by stack borrow and `guard_fn` if async).
        let rc = unsafe {
            WSASendTo(
                self.socket,
                bufs.as_ptr(),
                u32::try_from(count).expect("<= 16"),
                &raw mut sent,
                0,
                (&raw const target_raw).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
                ov,
                None,
            )
        };
        let err = if rc == 0 {
            0
        } else {
            // SAFETY: Reading Winsock error immediately after `WSASendTo`.
            unsafe { WSAGetLastError() }
        };
        Ok(finish_submit(
            &self.shared.submit_state,
            self.socket as HANDLE,
            op,
            rc == 0,
            sent,
            err,
            || Some(view_ref.extend_lifetime()),
        ))
    }

    pub(crate) async fn send_to(&self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        let fut = self.submit_send_to(&data, target)?;
        let n = match fut.try_into_ready() {
            Ok(res) => res? as usize,
            Err(pending) => pending.await? as usize,
        };
        Ok(n)
    }

    fn submit_recv_from<A: Allocator + Clone + Send + 'static>(&self, into: &mut BytesBuf<A>, max_len: usize) -> IocpOpFuture {
        if let Err(err) = self.shared.try_begin_op() {
            return IocpOpFuture::ready(Err(err));
        }
        let (ptr, cap) = {
            let unfilled = into.first_unfilled_slice();
            (unfilled.as_mut_ptr().cast::<u8>(), unfilled.len().min(max_len))
        };
        let mut wsa_buf = WSABUF {
            len: u32::try_from(cap).unwrap_or(u32::MAX),
            buf: ptr,
        };
        let mut flags: u32 = 0;
        let mut recvd: u32 = 0;
        let op = OpState::acquire(0);
        let ov = OpState::overlapped_ptr(op);
        // SAFETY: `from_ptr` is owned inside `op` and outlives any cancelled/racing `WSARecvFrom`.
        let (from_sock_ptr, from_len_ptr) = unsafe { OpState::install_peer_addr(op) };
        // SAFETY: `wsa_buf` points into `into` (pinned by `guard_fn` if async); peer buffers live in `op`.
        let rc = unsafe {
            WSARecvFrom(
                self.socket,
                &raw mut wsa_buf,
                1,
                &raw mut recvd,
                &raw mut flags,
                from_sock_ptr.cast::<SOCKADDR>(),
                from_len_ptr,
                ov,
                None,
            )
        };
        let err = if rc == 0 {
            0
        } else {
            // SAFETY: Reading Winsock error immediately after `WSARecvFrom`.
            unsafe { WSAGetLastError() }
        };
        finish_submit(&self.shared.submit_state, self.socket as HANDLE, op, rc == 0, recvd, err, || {
            Some(into.extend_lifetime())
        })
    }

    pub(crate) async fn recv_from_into<A: Allocator + Clone + Send + 'static>(
        &self,
        mut into: BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(usize, SocketAddr, BytesBuf<A>)> {
        // Ensure a contiguous writable span of at least `max_len` bytes so fragmented buffers
        // never silently truncate an incoming datagram.
        if max_len > 0 && into.first_unfilled_slice().len() < max_len {
            into.reserve_contiguous(max_len);
        }
        let fut = self.submit_recv_from(&mut into, max_len);
        let (n_u32, peer) = fut.await_with_peer().await?;
        let n = n_u32 as usize;
        // SAFETY: Kernel initialized `n` bytes in `into`.
        unsafe {
            into.advance(n);
        }
        Ok((n, peer, into))
    }

    pub(crate) async fn recv_from(&self) -> io::Result<(BytesView, SocketAddr)> {
        let buf = self.recv_pool.acquire_buf_or_global();
        let cap = buf.remaining_capacity();
        let (_, peer, buf) = self.recv_from_into(buf, cap).await?;
        Ok((buf.into_view(), peer))
    }
}

#[derive(Debug)]
pub(crate) struct IocpFile {
    handle: HANDLE,
    no_buffering: bool,
    shared: Arc<WinShared>,
    _context: ContextHandle<WindowsIoContext>,
}

// SAFETY: Win32 overlapped file `HANDLE` with explicit offsets per `OVERLAPPED` is `Send + Sync`.
unsafe impl Send for IocpFile {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for IocpFile {}

impl Drop for IocpFile {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            // SAFETY: Owned file handle closed once on drop.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

impl IocpFile {
    pub(crate) fn open(context: ContextHandle<WindowsIoContext>, path: &Path, opts: crate::fs::OpenOptions) -> io::Result<Self> {
        let shared = Arc::clone(context.shared()?);
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut access = 0u32;
        if opts.read {
            access |= GENERIC_READ;
        }
        if opts.write {
            access |= GENERIC_WRITE;
        }
        let disposition = match (opts.create, opts.truncate) {
            (true, true) => CREATE_ALWAYS,
            (true, false) => OPEN_ALWAYS,
            (false, true) => TRUNCATE_EXISTING,
            (false, false) => OPEN_EXISTING,
        };
        let no_buffering = opts.direct_io == crate::fs::DirectIo::Require;
        let mut flags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED;
        if no_buffering {
            flags |= FILE_FLAG_NO_BUFFERING;
        }
        // SAFETY: Valid UTF-16 path and Win32 creation flags.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                disposition,
                flags,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        if let Err(err) = shared.associate(handle) {
            // SAFETY: Cleanup unassociated file handle.
            unsafe { CloseHandle(handle) };
            return Err(err);
        }
        Ok(Self {
            handle,
            no_buffering,
            shared,
            _context: context,
        })
    }

    pub(crate) async fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        if len == 0 {
            return Ok((0, into));
        }
        if into.remaining_capacity() < len {
            if self.no_buffering {
                into.reserve_aligned(len, DMA_ALIGN);
            } else {
                into.reserve(len);
            }
        }
        let (ptr_addr, cap) = {
            let unfilled = into.first_unfilled_slice();
            (unfilled.as_mut_ptr().addr(), unfilled.len().min(len))
        };
        let aligned_ok = !self.no_buffering
            || ((ptr_addr & (DMA_ALIGN - 1)) == 0 && (cap & (DMA_ALIGN - 1)) == 0 && (offset & ((DMA_ALIGN - 1) as u64)) == 0);

        if aligned_ok {
            let fut = {
                let ptr = into.first_unfilled_slice().as_mut_ptr().cast::<u8>();
                self.submit_read_raw(offset, ptr, cap, || Some(into.extend_lifetime()))
            };
            let n = match match fut.try_into_ready() {
                Ok(res) => res,
                Err(pending) => pending.await,
            } {
                Ok(n) => n as usize,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 0,
                Err(e) => return Err(e),
            };
            // SAFETY: Kernel initialized `n` bytes in `into`.
            unsafe {
                into.advance(n);
            }
            return Ok((n, into));
        }

        let aligned_offset = offset & !((DMA_ALIGN - 1) as u64);
        let head_skip = usize::try_from(offset - aligned_offset).expect("< 4096");
        let aligned_len = (head_skip + len).next_multiple_of(DMA_ALIGN);
        let mut bounce = BytesBuf::with_capacity_aligned(aligned_len, DMA_ALIGN);
        let fut = {
            let bounce_ptr = bounce.first_unfilled_slice().as_mut_ptr().cast::<u8>();
            self.submit_read_raw(aligned_offset, bounce_ptr, aligned_len, || Some(bounce.extend_lifetime()))
        };
        let raw_read = match match fut.try_into_ready() {
            Ok(res) => res,
            Err(pending) => pending.await,
        } {
            Ok(n) => n as usize,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => 0,
            Err(e) => return Err(e),
        };
        // SAFETY: Kernel initialized `raw_read` bytes in `bounce`.
        unsafe {
            bounce.advance(raw_read);
        }
        let view = bounce.into_view();
        if raw_read <= head_skip {
            return Ok((0, into));
        }
        let copy_len = (raw_read - head_skip).min(len);
        let sub = view.range(head_skip..head_skip + copy_len);
        for s in sub.slices() {
            into.put_slice(s);
        }
        Ok((copy_len, into))
    }

    pub(crate) async fn write_at(&self, mut offset: u64, mut data: BytesView) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let all_dma_aligned = !self.no_buffering
            || ((offset & ((DMA_ALIGN - 1) as u64)) == 0
                && data
                    .slices()
                    .all(|s| s.is_empty() || ((s.as_ptr().addr() & (DMA_ALIGN - 1)) == 0 && (s.len() & (DMA_ALIGN - 1)) == 0)));

        if all_dma_aligned {
            let mut total = 0;
            while !data.is_empty() {
                let fut = {
                    let slice = data.first_slice();
                    self.submit_write_raw(offset, slice.as_ptr(), slice.len(), || Some(data.extend_lifetime()))
                };
                let n = match fut.try_into_ready() {
                    Ok(res) => res? as usize,
                    Err(pending) => pending.await? as usize,
                };
                if n == 0 {
                    return Err(io::Error::new(io::ErrorKind::WriteZero, "WriteFile wrote 0 bytes"));
                }
                offset += n as u64;
                total += n;
                data.advance(n);
            }
            return Ok(total);
        }

        if (offset & ((DMA_ALIGN - 1) as u64)) != 0 || (data.len() & (DMA_ALIGN - 1)) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "DirectIo::Require write requires 4 KiB-aligned offset and length",
            ));
        }
        let mut bounce = BytesBuf::with_capacity_aligned(data.len(), DMA_ALIGN);
        for s in data.slices() {
            bounce.put_slice(s);
        }
        let mut bounce_view = bounce.into_view();
        let mut total = 0;
        while !bounce_view.is_empty() {
            let fut = {
                let slice = bounce_view.first_slice();
                self.submit_write_raw(offset, slice.as_ptr(), slice.len(), || Some(bounce_view.extend_lifetime()))
            };
            let n = match fut.try_into_ready() {
                Ok(res) => res? as usize,
                Err(pending) => pending.await? as usize,
            };
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "WriteFile wrote 0 bytes"));
            }
            offset += n as u64;
            total += n;
            bounce_view.advance(n);
        }
        Ok(total)
    }

    fn submit_read_raw<F>(&self, offset: u64, ptr: *mut u8, len: usize, guard_fn: F) -> IocpOpFuture
    where
        F: FnOnce() -> Option<MemoryGuard>,
    {
        if let Err(err) = self.shared.try_begin_op() {
            return IocpOpFuture::ready(Err(err));
        }
        let op = OpState::acquire(offset);
        let ov = OpState::overlapped_ptr(op);
        let mut read: u32 = 0;
        // SAFETY: `ptr` is valid for `len` writable bytes pinned by stack borrow (and `guard_fn` if async).
        let ok = unsafe { ReadFile(self.handle, ptr.cast(), u32::try_from(len).unwrap_or(u32::MAX), &raw mut read, ov) };
        let err = if ok != 0 {
            0
        } else {
            io::Error::last_os_error().raw_os_error().unwrap_or(0)
        };
        if ok == 0 && err == 38 {
            // SAFETY: Sync `ERROR_HANDLE_EOF`; kernel never queued an IOCP packet.
            unsafe {
                OpState::recycle_sole_owner(op);
            }
            self.shared.end_op();
            return IocpOpFuture::ready(Ok(0));
        }
        finish_submit(&self.shared.submit_state, self.handle, op, ok != 0, read, err, guard_fn)
    }

    fn submit_write_raw<F>(&self, offset: u64, ptr: *const u8, len: usize, guard_fn: F) -> IocpOpFuture
    where
        F: FnOnce() -> Option<MemoryGuard>,
    {
        if let Err(err) = self.shared.try_begin_op() {
            return IocpOpFuture::ready(Err(err));
        }
        let op = OpState::acquire(offset);
        let ov = OpState::overlapped_ptr(op);
        let mut written: u32 = 0;
        // SAFETY: `ptr` is valid for `len` readable bytes pinned by stack borrow (and `guard_fn` if async).
        let ok = unsafe {
            WriteFile(
                self.handle,
                ptr.cast(),
                u32::try_from(len).unwrap_or(u32::MAX),
                &raw mut written,
                ov,
            )
        };
        let err = if ok != 0 {
            0
        } else {
            io::Error::last_os_error().raw_os_error().unwrap_or(0)
        };
        finish_submit(&self.shared.submit_state, self.handle, op, ok != 0, written, err, guard_fn)
    }
}

pub(crate) fn socket_local_addr(socket: SOCKET) -> io::Result<SocketAddr> {
    // SAFETY: `SOCKADDR_IN` is valid when zeroed.
    let mut raw: SOCKADDR_IN = unsafe { std::mem::zeroed() };
    let mut len = i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32");
    // SAFETY: Querying local address of live socket.
    if unsafe { getsockname(socket, (&raw mut raw).cast::<SOCKADDR>(), &raw mut len) } == SOCKET_ERROR {
        return Err(io::Error::last_os_error());
    }
    Ok(from_sockaddr_in(&raw))
}

pub(crate) fn socket_peer_addr(socket: SOCKET) -> io::Result<SocketAddr> {
    // SAFETY: `SOCKADDR_IN` is valid when zeroed.
    let mut raw: SOCKADDR_IN = unsafe { std::mem::zeroed() };
    let mut len = i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32");
    // SAFETY: Querying peer address of connected socket.
    if unsafe { getpeername(socket, (&raw mut raw).cast::<SOCKADDR>(), &raw mut len) } == SOCKET_ERROR {
        return Err(io::Error::last_os_error());
    }
    Ok(from_sockaddr_in(&raw))
}

pub(crate) fn socket_set_nodelay(socket: SOCKET, nodelay: bool) -> io::Result<()> {
    let val: i32 = i32::from(nodelay);
    // SAFETY: Setting `TCP_NODELAY` on live socket.
    if unsafe {
        setsockopt(
            socket,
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

pub(crate) fn socket_set_linger_zero(socket: SOCKET) -> io::Result<()> {
    let linger = LINGER { l_onoff: 1, l_linger: 0 };
    // SAFETY: Setting `SO_LINGER` on live socket.
    if unsafe {
        setsockopt(
            socket,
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

pub(crate) fn socket_shutdown_write(socket: SOCKET) -> io::Result<()> {
    // SAFETY: Standard Winsock half-close on live socket.
    if unsafe { shutdown(socket, SD_SEND) } == SOCKET_ERROR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
