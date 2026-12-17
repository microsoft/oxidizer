// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Win32 IOCP UDP socket (`WSARecvFrom` / `WSASendTo`).

use std::alloc::Allocator;
use std::io;
use std::net::SocketAddr;
use std::ptr;
use std::sync::Arc;

use arty::io::ContextHandle;
use arty::task::Context;
use arty_io_slab::RecvPool;
use bytesbuf::{BytesBuf, BytesView};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IPPROTO_UDP, SOCK_DGRAM, SOCKADDR, SOCKADDR_IN, SOCKET, SOCKET_ERROR, WSA_FLAG_OVERLAPPED, WSABUF, WSAGetLastError,
    WSARecvFrom, WSASendTo, WSASocketW, bind, closesocket, getsockname,
};

use crate::driver::{IocpContext, OpState, finish_submit, from_sockaddr_in, to_sockaddr_in};

/// Native Win32 IOCP async UDP socket.
#[derive(Debug)]
pub struct IocpUdpSocket {
    socket: SOCKET,
    _context: ContextHandle<IocpContext>,
}

impl Drop for IocpUdpSocket {
    fn drop(&mut self) {
        // SAFETY: Owned Winsock socket closed once on drop.
        unsafe {
            closesocket(self.socket);
        }
    }
}

impl IocpUdpSocket {
    /// Binds an overlapped UDP socket on `addr` and associates it with Arty's IOCP driver.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = IocpContext::from_task(cx)?;
        // SAFETY: Creating an IPv4 overlapped UDP socket after `WSAStartup`.
        let socket = unsafe {
            WSASocketW(
                i32::from(AF_INET),
                SOCK_DGRAM,
                IPPROTO_UDP,
                ptr::null(),
                0,
                WSA_FLAG_OVERLAPPED,
            )
        };
        if socket == !0usize {
            return Err(io::Error::last_os_error());
        }
        let raw_addr = to_sockaddr_in(addr)?;
        // SAFETY: Binding socket to valid `SOCKADDR_IN`.
        let rc = unsafe {
            bind(
                socket,
                (&raw const raw_addr).cast::<SOCKADDR>(),
                i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
            )
        };
        if rc == SOCKET_ERROR {
            let err = io::Error::last_os_error();
            // SAFETY: Cleaning up failed socket.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        if let Err(err) = context.associate(socket as HANDLE) {
            // SAFETY: Cleaning up unassociated socket.
            unsafe { closesocket(socket) };
            return Err(err);
        }
        Ok(Self {
            socket,
            _context: context,
        })
    }

    /// Returns the bound local socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        // SAFETY: `SOCKADDR_IN` is a plain POD WinSock struct valid when zeroed.
        let mut raw: SOCKADDR_IN = unsafe { std::mem::zeroed() };
        let mut len = i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32");
        // SAFETY: Querying local address of live socket.
        let rc = unsafe { getsockname(self.socket, (&raw mut raw).cast::<SOCKADDR>(), &raw mut len) };
        if rc == SOCKET_ERROR {
            return Err(io::Error::last_os_error());
        }
        Ok(from_sockaddr_in(&raw))
    }

    fn submit_send_to(&self, data: &BytesView, target: SocketAddr) -> io::Result<crate::driver::IocpOpFuture> {
        let target_raw = to_sockaddr_in(target)?;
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
        let guard = data.extend_lifetime();
        let op = OpState::new(0, Some(guard));
        let ov = Arc::into_raw(Arc::clone(&op))
            .cast::<windows_sys::Win32::System::IO::OVERLAPPED>()
            .cast_mut();
        let mut sent: u32 = 0;
        // SAFETY: `bufs` points into `data` pinned by `guard` inside `OpState` until IOCP completion.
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
            // SAFETY: Reading thread-local Winsock error immediately after `WSASendTo`.
            unsafe { WSAGetLastError() }
        };
        Ok(finish_submit(self.socket as HANDLE, op, rc == 0, sent, err))
    }

    /// Sends one datagram (vectored up to 16 `WSABUF` slices directly from `BytesView`) to `target`.
    pub async fn send_to(&self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        let fut = self.submit_send_to(&data, target)?;
        Ok(fut.await? as usize)
    }

    fn submit_recv_from<A: Allocator + Clone + Send + 'static>(
        &self,
        into: &mut BytesBuf<A>,
        max_len: usize,
        from_box: &mut (SOCKADDR_IN, i32),
    ) -> crate::driver::IocpOpFuture {
        let (ptr, cap) = {
            let unfilled = into.first_unfilled_slice();
            let cap = unfilled.len().min(max_len);
            (unfilled.as_mut_ptr().cast::<u8>(), cap)
        };
        let guard = into.extend_lifetime();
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
        // SAFETY: `wsa_buf` points into `into` pinned by `guard`; `from_box` lives across `.await`.
        let rc = unsafe {
            WSARecvFrom(
                self.socket,
                &raw mut wsa_buf,
                1,
                &raw mut recvd,
                &raw mut flags,
                (&raw mut from_box.0).cast::<SOCKADDR>(),
                &raw mut from_box.1,
                ov,
                None,
            )
        };
        let err = if rc == 0 {
            0
        } else {
            // SAFETY: Reading thread-local Winsock error immediately after `WSARecvFrom`.
            unsafe { WSAGetLastError() }
        };
        finish_submit(self.socket as HANDLE, op, rc == 0, recvd, err)
    }

    /// Receives one datagram directly into a caller-supplied `BytesBuf<A>` (`MaybeUninit`, zero zero-init!).
    pub async fn recv_from_into<A: Allocator + Clone + Send + 'static>(
        &self,
        mut into: BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(usize, SocketAddr, BytesBuf<A>)> {
        if into.remaining_capacity() < max_len {
            into.reserve(max_len);
        }
        // SAFETY: `SOCKADDR_IN` is a plain POD WinSock struct valid when zeroed.
        let mut from_box: Box<(SOCKADDR_IN, i32)> = Box::new((
            unsafe { std::mem::zeroed() },
            i32::try_from(size_of::<SOCKADDR_IN>()).expect("SOCKADDR_IN fits i32"),
        ));
        let fut = self.submit_recv_from(&mut into, max_len, &mut from_box);
        let n = fut.await? as usize;
        // SAFETY: Kernel initialized `n` bytes in `into`'s first unfilled slice.
        unsafe {
            into.advance(n);
        }
        Ok((n, from_sockaddr_in(&from_box.0), into))
    }

    /// Receives one datagram into a zero-allocation [`RecvPool`] slot and freezes it into a [`BytesView`].
    pub async fn recv_from_pool(&self, pool: &RecvPool) -> io::Result<(BytesView, SocketAddr)> {
        let buf = pool.acquire_buf_or_global();
        let cap = buf.remaining_capacity();
        let (_, peer, buf) = self.recv_from_into(buf, cap).await?;
        Ok((buf.into_view(), peer))
    }
}
