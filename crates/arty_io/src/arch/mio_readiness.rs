// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cross-platform readiness backend (`epoll` on Linux, `kqueue` on macOS/BSD,
//! `AFD_POLL` on Windows) built on `arty_mio`, plus blocking-pool positioned File I/O.

use std::alloc::Allocator;
use std::fs::{File as StdFile, OpenOptions as StdOpenOptions};
use std::future::poll_fn;
#[cfg(windows)]
use std::io::Read as _;
use std::io::{self, IoSlice, Write as _};
use std::mem::MaybeUninit;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use arty::io::ContextHandle;
use arty::task::{Context, Scheduler};
use arty_mio::{MioContext, MioOptions, Registered};
use bytesbuf::{BytesBuf, BytesView};
use mio::Interest;
use mio::net::{TcpListener as MioRawListener, TcpStream as MioRawStream, UdpSocket as MioRawUdp};
use parking_lot::Mutex;

use crate::arch::zero_uninit_slice;
use crate::config_impl::DEFAULT_READ_CHUNK_SIZE;
use crate::slab::{PinnedSlabPool, RecvPool};

#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
struct RawHandle(usize);

#[cfg(unix)]
#[derive(Clone, Copy, Debug)]
struct RawHandle(i32);

#[cfg(windows)]
#[inline]
fn raw_stream_handle(stream: &MioRawStream) -> RawHandle {
    use std::os::windows::io::AsRawSocket as _;
    RawHandle(usize::try_from(stream.as_raw_socket()).expect("64-bit Windows SOCKET fits usize"))
}

#[cfg(unix)]
#[inline]
fn raw_stream_handle(stream: &MioRawStream) -> RawHandle {
    use std::os::unix::io::AsRawFd as _;
    RawHandle(stream.as_raw_fd())
}

#[cfg(windows)]
#[inline]
fn raw_udp_handle(sock: &MioRawUdp) -> RawHandle {
    use std::os::windows::io::AsRawSocket as _;
    RawHandle(usize::try_from(sock.as_raw_socket()).expect("64-bit Windows SOCKET fits usize"))
}

#[cfg(unix)]
#[inline]
fn raw_udp_handle(sock: &MioRawUdp) -> RawHandle {
    use std::os::unix::io::AsRawFd as _;
    RawHandle(sock.as_raw_fd())
}

/// Shared default [`RecvPool`] for readiness TCP/UDP sockets when the caller does
/// not supply a custom pool (4 MiB = 64 × 64 KiB, allocated lazily).
fn default_readiness_pool() -> Option<RecvPool> {
    static POOL: OnceLock<Option<RecvPool>> = OnceLock::new();
    POOL.get_or_init(|| PinnedSlabPool::new(DEFAULT_READ_CHUNK_SIZE, 64).ok().map(RecvPool::new))
        .clone()
}

/// Lock-free non-blocking raw `recv` straight into `&mut [MaybeUninit<u8>]` without
/// touching `Mutex<Registered>` or zero-initializing the destination buffer.
#[inline]
fn try_recv_raw_uninit(handle: RawHandle, dst: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
    if dst.is_empty() {
        return Ok(0);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::{SOCKET_ERROR, WSAEWOULDBLOCK, WSAGetLastError, recv};

        let len = i32::try_from(dst.len()).unwrap_or(i32::MAX);
        // SAFETY: `dst` is valid for `len` writable bytes; `handle` is kept alive by `Arc<Mutex<Registered>>`.
        let n = unsafe { recv(handle.0, dst.as_mut_ptr().cast::<u8>(), len, 0) };
        if n != SOCKET_ERROR {
            return Ok(usize::try_from(n).expect("non-negative recv byte count"));
        }
        // SAFETY: Reading Winsock error immediately after `recv`.
        let err = unsafe { WSAGetLastError() };
        if err == WSAEWOULDBLOCK {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        Err(io::Error::from_raw_os_error(err))
    }
    #[cfg(unix)]
    {
        // SAFETY: `dst` is valid for `dst.len()` writable bytes; `handle` is kept alive by `Arc<Mutex<Registered>>`.
        let n = unsafe { libc::recv(handle.0, dst.as_mut_ptr().cast::<libc::c_void>(), dst.len(), 0) };
        if n >= 0 {
            return Ok(usize::try_from(n).expect("non-negative recv byte count"));
        }
        Err(io::Error::last_os_error())
    }
}

/// Lock-free non-blocking raw `send` of a single contiguous slice without touching `Mutex<Registered>`.
#[inline]
fn try_send_raw_slice(handle: RawHandle, src: &[u8]) -> io::Result<usize> {
    if src.is_empty() {
        return Ok(0);
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::{SOCKET_ERROR, WSAEWOULDBLOCK, WSAGetLastError, send};

        let len = i32::try_from(src.len()).unwrap_or(i32::MAX);
        // SAFETY: `src` is valid for `len` readable bytes; `handle` is kept alive by `Arc<Mutex<Registered>>`.
        let n = unsafe { send(handle.0, src.as_ptr(), len, 0) };
        if n != SOCKET_ERROR {
            return Ok(usize::try_from(n).expect("non-negative send byte count"));
        }
        // SAFETY: Reading Winsock error immediately after `send`.
        let err = unsafe { WSAGetLastError() };
        if err == WSAEWOULDBLOCK {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        Err(io::Error::from_raw_os_error(err))
    }
    #[cfg(unix)]
    {
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_NOSIGNAL;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;
        // SAFETY: `src` is valid for `src.len()` readable bytes; `handle` is kept alive by `Arc<Mutex<Registered>>`.
        let n = unsafe { libc::send(handle.0, src.as_ptr().cast::<libc::c_void>(), src.len(), flags) };
        if n >= 0 {
            return Ok(usize::try_from(n).expect("non-negative send byte count"));
        }
        Err(io::Error::last_os_error())
    }
}

/// Non-blocking raw UDP `recvfrom` straight into `&mut [MaybeUninit<u8>]` without `memset(0)`.
#[inline]
fn try_recvfrom_raw_uninit(handle: RawHandle, dst: &mut [MaybeUninit<u8>]) -> io::Result<(usize, SocketAddr)> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::{
            AF_INET, AF_INET6, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKADDR_STORAGE, SOCKET_ERROR, WSAEWOULDBLOCK, WSAGetLastError,
            recvfrom,
        };

        // SAFETY: `SOCKADDR_STORAGE` is plain C POD valid when zeroed.
        let mut storage: SOCKADDR_STORAGE = unsafe { std::mem::zeroed() };
        let mut addr_len = i32::try_from(size_of::<SOCKADDR_STORAGE>()).expect("SOCKADDR_STORAGE fits i32");
        let len = i32::try_from(dst.len()).unwrap_or(i32::MAX);
        // SAFETY: `dst` has `len` writable bytes and `storage` holds `addr_len` writable bytes.
        let n = unsafe {
            recvfrom(
                handle.0,
                dst.as_mut_ptr().cast::<u8>(),
                len,
                0,
                (&raw mut storage).cast::<SOCKADDR>(),
                &raw mut addr_len,
            )
        };
        if n == SOCKET_ERROR {
            // SAFETY: Reading Winsock error immediately after `recvfrom`.
            let err = unsafe { WSAGetLastError() };
            if err == WSAEWOULDBLOCK {
                return Err(io::Error::from(io::ErrorKind::WouldBlock));
            }
            return Err(io::Error::from_raw_os_error(err));
        }
        let peer = match storage.ss_family {
            f if f == AF_INET => {
                // SAFETY: `ss_family == AF_INET` guarantees a valid `SOCKADDR_IN`.
                let sa = unsafe { std::ptr::read_unaligned((&raw const storage).cast::<SOCKADDR_IN>()) };
                // SAFETY: Reading IPv4 4-byte address union field.
                let octets = unsafe { sa.sin_addr.S_un.S_addr }.to_ne_bytes();
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), u16::from_be(sa.sin_port)))
            }
            f if f == AF_INET6 => {
                // SAFETY: `ss_family == AF_INET6` guarantees a valid `SOCKADDR_IN6`.
                let sa = unsafe { std::ptr::read_unaligned((&raw const storage).cast::<SOCKADDR_IN6>()) };
                // SAFETY: Reading IPv6 16-byte address union field.
                let octets = unsafe { sa.sin6_addr.u.Byte };
                // SAFETY: Reading IPv6 scope ID union field from valid `SOCKADDR_IN6`.
                let scope_id = unsafe { sa.Anonymous.sin6_scope_id };
                SocketAddr::V6(SocketAddrV6::new(
                    Ipv6Addr::from(octets),
                    u16::from_be(sa.sin6_port),
                    sa.sin6_flowinfo,
                    scope_id,
                ))
            }
            _ => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        };
        Ok((usize::try_from(n).expect("non-negative recvfrom byte count"), peer))
    }
    #[cfg(unix)]
    {
        // SAFETY: `sockaddr_storage` is plain C POD valid when zeroed.
        let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let mut addr_len = u32::try_from(size_of::<libc::sockaddr_storage>()).expect("sockaddr_storage fits u32");
        // SAFETY: `dst` has `dst.len()` writable bytes and `storage` holds `addr_len` writable bytes.
        let n = unsafe {
            libc::recvfrom(
                handle.0,
                dst.as_mut_ptr().cast::<libc::c_void>(),
                dst.len(),
                0,
                (&raw mut storage).cast::<libc::sockaddr>(),
                &raw mut addr_len,
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let family = i32::from(storage.ss_family);
        let peer = if family == libc::AF_INET {
            // SAFETY: `ss_family == AF_INET` guarantees a valid `sockaddr_in`.
            let sa = unsafe { std::ptr::read_unaligned((&raw const storage).cast::<libc::sockaddr_in>()) };
            let octets = sa.sin_addr.s_addr.to_ne_bytes();
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), u16::from_be(sa.sin_port)))
        } else if family == libc::AF_INET6 {
            // SAFETY: `ss_family == AF_INET6` guarantees a valid `sockaddr_in6`.
            let sa = unsafe { std::ptr::read_unaligned((&raw const storage).cast::<libc::sockaddr_in6>()) };
            SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(sa.sin6_addr.s6_addr),
                u16::from_be(sa.sin6_port),
                sa.sin6_flowinfo,
                sa.sin6_scope_id,
            ))
        } else {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
        };
        Ok((usize::try_from(n).expect("non-negative recvfrom byte count"), peer))
    }
}

pub(crate) fn mio_context(cx: &Context) -> io::Result<ContextHandle<MioContext>> {
    cx.io()
        .context::<MioContext>(|| Ok(MioOptions::default()))
        .map_err(io::Error::other)
}

#[derive(Debug)]
pub(crate) struct MioTcpListener {
    context: ContextHandle<MioContext>,
    registered: Registered<MioRawListener>,
    recv_pool: Option<RecvPool>,
}

impl MioTcpListener {
    pub(crate) fn bind(cx: &Context, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawListener::bind(addr)?;
        let registered = context.register(raw, Interest::READABLE).map_err(io::Error::other)?;
        Ok(Self {
            context,
            registered,
            recv_pool: recv_pool.or_else(default_readiness_pool),
        })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.registered.source().map_err(io::Error::other)?.local_addr()
    }

    pub(crate) async fn accept(&mut self) -> io::Result<(MioTcpStream, SocketAddr)> {
        loop {
            match self.registered.source().map_err(io::Error::other)?.accept() {
                Ok((stream, peer)) => {
                    let raw_handle = raw_stream_handle(&stream);
                    let registered = self
                        .context
                        .register(stream, Interest::READABLE | Interest::WRITABLE)
                        .map_err(io::Error::other)?;
                    return Ok((
                        MioTcpStream {
                            raw_handle,
                            registered: Arc::new(Mutex::new(registered)),
                            recv_pool: self.recv_pool.clone(),
                        },
                        peer,
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.registered.read_ready().await.map_err(io::Error::other)?;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct MioTcpStream {
    raw_handle: RawHandle,
    registered: Arc<Mutex<Registered<MioRawStream>>>,
    recv_pool: Option<RecvPool>,
}

#[derive(Debug)]
pub(crate) struct MioTcpReadHalf {
    raw_handle: RawHandle,
    registered: Arc<Mutex<Registered<MioRawStream>>>,
    recv_pool: Option<RecvPool>,
}

#[derive(Debug)]
pub(crate) struct MioTcpWriteHalf {
    raw_handle: RawHandle,
    registered: Arc<Mutex<Registered<MioRawStream>>>,
}

impl MioTcpStream {
    pub(crate) async fn connect(cx: &Context, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawStream::connect(addr)?;
        let raw_handle = raw_stream_handle(&raw);
        let mut registered = context
            .register(raw, Interest::READABLE | Interest::WRITABLE)
            .map_err(io::Error::other)?;

        loop {
            poll_fn(|task_cx| registered.poll_write_ready(task_cx))
                .await
                .map_err(io::Error::other)?;
            let src = registered.source().map_err(io::Error::other)?;
            if let Some(err) = src.take_error()? {
                return Err(err);
            }
            match src.peer_addr() {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::NotConnected || e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }

        Ok(Self {
            raw_handle,
            registered: Arc::new(Mutex::new(registered)),
            recv_pool: recv_pool.or_else(default_readiness_pool),
        })
    }

    pub(crate) fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        self.registered.lock().source().map_err(io::Error::other)?.set_nodelay(nodelay)
    }

    pub(crate) fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.registered.lock().source().map_err(io::Error::other)?.peer_addr()
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.registered.lock().source().map_err(io::Error::other)?.local_addr()
    }

    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        self.registered.lock().source().map_err(io::Error::other)?.shutdown(Shutdown::Write)
    }

    pub(crate) fn into_split(self) -> (MioTcpReadHalf, MioTcpWriteHalf) {
        (
            MioTcpReadHalf {
                raw_handle: self.raw_handle,
                registered: Arc::clone(&self.registered),
                recv_pool: self.recv_pool,
            },
            MioTcpWriteHalf {
                raw_handle: self.raw_handle,
                registered: self.registered,
            },
        )
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(self.raw_handle, &self.registered, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(self.raw_handle, &self.registered, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        read_any_impl(self.raw_handle, &self.registered, self.recv_pool.as_ref()).await
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(self.raw_handle, &self.registered, data).await
    }
}

impl MioTcpReadHalf {
    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(self.raw_handle, &self.registered, len, into).await
    }

    pub(crate) async fn read_into<A: Allocator + Clone + Send + 'static>(&self, into: BytesBuf<A>) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(self.raw_handle, &self.registered, into).await
    }

    pub(crate) async fn read(&self) -> io::Result<BytesBuf> {
        read_any_impl(self.raw_handle, &self.registered, self.recv_pool.as_ref()).await
    }
}

impl MioTcpWriteHalf {
    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        self.registered.lock().source().map_err(io::Error::other)?.shutdown(Shutdown::Write)
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(self.raw_handle, &self.registered, data).await
    }
}

async fn read_at_most_impl<A: Allocator + Clone + Send + 'static>(
    raw_handle: RawHandle,
    registered: &Mutex<Registered<MioRawStream>>,
    len: usize,
    mut buf: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if len == 0 {
        return Ok((0, buf));
    }
    if buf.remaining_capacity() == 0 {
        buf.reserve(len);
    }

    loop {
        let unfilled = buf.first_unfilled_slice();
        let cap = unfilled.len().min(len);
        // Lock-free raw `recv` directly into `MaybeUninit<u8>`; only touch `Mutex<Registered>` on `WouldBlock`.
        match try_recv_raw_uninit(raw_handle, &mut unfilled[..cap]) {
            Ok(n) => {
                // SAFETY: `try_recv_raw_uninit` initialized `unfilled[..n]`.
                unsafe {
                    buf.advance(n);
                }
                return Ok((n, buf));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // On Windows (`AFD_POLL`), `mio::net::TcpStream` uses one-shot readiness that is
                // re-armed inside `mio`'s `Read::read` (`IoSourceState::do_io`) on `WouldBlock`.
                #[cfg(windows)]
                {
                    let mut one = [0u8; 1];
                    let rearm = {
                        let guard = registered.lock();
                        let mut src = guard.source().map_err(io::Error::other)?;
                        src.read(&mut one)
                    };
                    match rearm {
                        Ok(0) => return Ok((0, buf)),
                        Ok(1) => {
                            unfilled[0].write(one[0]);
                            let extra = if cap > 1 {
                                try_recv_raw_uninit(raw_handle, &mut unfilled[1..cap]).unwrap_or(0)
                            } else {
                                0
                            };
                            // SAFETY: Initialized byte 0 via `one[0]` and `extra` following bytes via `try_recv_raw_uninit`.
                            unsafe {
                                buf.advance(1 + extra);
                            }
                            return Ok((1 + extra, buf));
                        }
                        Ok(n) => {
                            // SAFETY: `one` has length 1, so `n <= 1`; unreachable but handled safely.
                            unsafe {
                                buf.advance(n);
                            }
                            return Ok((n, buf));
                        }
                        Err(re) if re.kind() == io::ErrorKind::WouldBlock => {}
                        Err(re) if re.kind() == io::ErrorKind::Interrupted => continue,
                        Err(re) => return Err(re),
                    }
                }
                poll_fn(|cx| registered.lock().poll_read_ready(cx))
                    .await
                    .map_err(io::Error::other)?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

async fn read_more_impl<A: Allocator + Clone + Send + 'static>(
    raw_handle: RawHandle,
    registered: &Mutex<Registered<MioRawStream>>,
    mut buf: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if buf.remaining_capacity() == 0 {
        buf.reserve(DEFAULT_READ_CHUNK_SIZE);
    }
    let cap = buf.first_unfilled_slice().len();
    read_at_most_impl(raw_handle, registered, cap, buf).await
}

async fn read_any_impl(
    raw_handle: RawHandle,
    registered: &Mutex<Registered<MioRawStream>>,
    recv_pool: Option<&RecvPool>,
) -> io::Result<BytesBuf> {
    let buf = match recv_pool {
        Some(pool) => pool.acquire_buf_or_global(),
        None => BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE),
    };
    let (_, buf) = read_more_impl(raw_handle, registered, buf).await?;
    Ok(buf)
}

async fn write_impl(raw_handle: RawHandle, registered: &Mutex<Registered<MioRawStream>>, mut data: BytesView) -> io::Result<()> {
    while !data.is_empty() {
        let attempt = if data.slices().len() == 1 {
            // Lock-free 1-slice fast path: zero Mutex lock, zero IoSlice array construction.
            try_send_raw_slice(raw_handle, data.first_slice())
        } else {
            let mut iovecs = [IoSlice::new(&[]); 16];
            let mut count = 0;
            for slice in data.slices() {
                if count == iovecs.len() {
                    break;
                }
                if !slice.is_empty() {
                    iovecs[count] = IoSlice::new(slice);
                    count += 1;
                }
            }
            if count == 0 {
                break;
            }
            if count == 1 {
                try_send_raw_slice(raw_handle, &iovecs[0])
            } else {
                let guard = registered.lock();
                let mut src = guard.source().map_err(io::Error::other)?;
                src.write_vectored(&iovecs[..count])
            }
        };
        match attempt {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "TCP write returned 0 bytes")),
            Ok(n) => data.advance(n),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // On Windows (`AFD_POLL`), `mio::net::TcpStream` re-arms one-shot write readiness
                // inside `mio`'s `Write::write` (`IoSourceState::do_io`) when `WouldBlock` is observed.
                #[cfg(windows)]
                {
                    let head = data.first_slice();
                    if !head.is_empty() {
                        let rearm = {
                            let guard = registered.lock();
                            let mut src = guard.source().map_err(io::Error::other)?;
                            src.write(&head[..1])
                        };
                        match rearm {
                            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "TCP write returned 0 bytes")),
                            Ok(n) => {
                                data.advance(n);
                                continue;
                            }
                            Err(re) if re.kind() == io::ErrorKind::WouldBlock => {}
                            Err(re) if re.kind() == io::ErrorKind::Interrupted => continue,
                            Err(re) => return Err(re),
                        }
                    }
                }
                poll_fn(|cx| registered.lock().poll_write_ready(cx))
                    .await
                    .map_err(io::Error::other)?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct MioUdpSocket {
    raw_handle: RawHandle,
    registered: Registered<MioRawUdp>,
    recv_pool: Option<RecvPool>,
}

impl MioUdpSocket {
    pub(crate) fn bind(cx: &Context, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawUdp::bind(addr)?;
        let raw_handle = raw_udp_handle(&raw);
        let registered = context
            .register(raw, Interest::READABLE | Interest::WRITABLE)
            .map_err(io::Error::other)?;
        Ok(Self {
            raw_handle,
            registered,
            recv_pool: recv_pool.or_else(default_readiness_pool),
        })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.registered.source().map_err(io::Error::other)?.local_addr()
    }

    pub(crate) async fn send_to(&mut self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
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

    pub(crate) async fn recv_from_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        mut buf: BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(usize, SocketAddr, BytesBuf<A>)> {
        // Ensure a single contiguous writable span of at least `max_len` bytes so fragmented
        // caller buffers never silently truncate an incoming datagram.
        if max_len > 0 && buf.first_unfilled_slice().len() < max_len {
            buf.reserve_contiguous(max_len);
        }
        loop {
            let unfilled = buf.first_unfilled_slice();
            let cap = unfilled.len().min(max_len);
            match try_recvfrom_raw_uninit(self.raw_handle, &mut unfilled[..cap]) {
                Ok((n, peer)) => {
                    // SAFETY: `try_recvfrom_raw_uninit` initialized `unfilled[..n]`.
                    unsafe {
                        buf.advance(n);
                    }
                    return Ok((n, peer, buf));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    // On Windows (`AFD_POLL`), re-arm one-shot readiness via `mio`'s `recv_from`
                    // without truncating datagrams.
                    #[cfg(windows)]
                    {
                        let dst = zero_uninit_slice(&mut unfilled[..cap]);
                        match self.registered.source().map_err(io::Error::other)?.recv_from(dst) {
                            Ok((n, peer)) => {
                                // SAFETY: `mio::net::UdpSocket::recv_from` wrote `n` bytes into `dst`.
                                unsafe {
                                    buf.advance(n);
                                }
                                return Ok((n, peer, buf));
                            }
                            Err(re) if re.kind() == io::ErrorKind::WouldBlock => {}
                            Err(re) if re.kind() == io::ErrorKind::Interrupted => continue,
                            Err(re) => return Err(re),
                        }
                    }
                    self.registered.read_ready().await.map_err(io::Error::other)?;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    pub(crate) async fn recv_from(&mut self) -> io::Result<(BytesView, SocketAddr)> {
        let buf = match &self.recv_pool {
            Some(pool) => pool.acquire_buf_or_global(),
            None => BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE),
        };
        let cap = buf.remaining_capacity();
        let (_, peer, buf) = self.recv_from_into(buf, cap).await?;
        Ok((buf.into_view(), peer))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BlockingFile {
    file: Arc<StdFile>,
    scheduler: Scheduler,
}

impl BlockingFile {
    pub(crate) fn open(cx: &Context, path: &Path, opts: &StdOpenOptions) -> io::Result<Self> {
        let file = opts.open(path)?;
        Ok(Self {
            file: Arc::new(file),
            scheduler: cx.scheduler().clone(),
        })
    }

    pub(crate) async fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        let file = Arc::clone(&self.file);
        self.scheduler
            .spawn_blocking(move || {
                if into.remaining_capacity() < len {
                    into.reserve(len);
                }
                let unfilled = into.first_unfilled_slice();
                let cap = unfilled.len().min(len);
                let dst = zero_uninit_slice(&mut unfilled[..cap]);
                let n = read_at_sync(&file, offset, dst)?;
                // SAFETY: `dst[..n]` was initialized and filled above.
                unsafe {
                    into.advance(n);
                }
                Ok((n, into))
            })
            .await
            .map_err(io::Error::other)?
    }

    pub(crate) async fn write_at(&self, mut offset: u64, data: BytesView) -> io::Result<usize> {
        let file = Arc::clone(&self.file);
        self.scheduler
            .spawn_blocking(move || {
                let mut total = 0;
                for slice in data.slices() {
                    let mut rem = slice;
                    while !rem.is_empty() {
                        let n = write_at_sync(&file, offset, rem)?;
                        if n == 0 {
                            return Err(io::Error::new(io::ErrorKind::WriteZero, "file write_at returned 0"));
                        }
                        offset += n as u64;
                        total += n;
                        rem = &rem[n..];
                    }
                }
                Ok(total)
            })
            .await
            .map_err(io::Error::other)?
    }
}

#[cfg(windows)]
fn read_at_sync(file: &StdFile, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt as _;
    file.seek_read(buf, offset)
}

#[cfg(unix)]
fn read_at_sync(file: &StdFile, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    file.read_at(buf, offset)
}

#[cfg(windows)]
fn write_at_sync(file: &StdFile, offset: u64, buf: &[u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt as _;
    file.seek_write(buf, offset)
}

#[cfg(unix)]
fn write_at_sync(file: &StdFile, offset: u64, buf: &[u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    file.write_at(buf, offset)
}
