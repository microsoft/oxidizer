// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! TCP, UDP, and File handles driven by [`UringContext`] across all 4 `io_uring`
//! modes: `READV`/`WRITEV`, `READ_FIXED`/`WRITE_FIXED`, `PBUF_RING`, and `SEND_ZC`.

use std::alloc::Allocator;
use std::fs::{File, OpenOptions};
use std::io::{self, IoSlice, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use arty::io::ContextHandle;
use arty::task::Context;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read, Write};

use crate::ring::{
    IORING_CQE_F_BUFFER, IORING_CQE_F_MORE, IORING_CQE_F_NOTIF, SendZcOrder, UringContext, UringCqe, UringOpFuture,
};

const DEFAULT_READ_CHUNK: usize = 64 * 1024;

#[inline]
fn zero_uninit_slice(slice: &mut [std::mem::MaybeUninit<u8>]) -> &mut [u8] {
    let ptr = slice.as_mut_ptr().cast::<u8>();
    let len = slice.len();
    // SAFETY: `ptr` is valid for `len` writable bytes.
    unsafe {
        std::ptr::write_bytes(ptr, 0, len);
    }
    // SAFETY: Every byte in `ptr..ptr + len` was just initialized above.
    unsafe { std::slice::from_raw_parts_mut(ptr, len) }
}

/// Async TCP listener integrated with [`UringContext`].
#[derive(Debug)]
pub struct UringTcpListener {
    listener: Arc<TcpListener>,
    context: ContextHandle<UringContext>,
    scheduler: arty::task::Scheduler,
}

impl UringTcpListener {
    /// Binds a TCP listener on `addr`.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = UringContext::from_task(cx)?;
        Self::bind_with_context(cx, context, addr)
    }

    /// Binds a TCP listener using an explicit [`ContextHandle<UringContext>`].
    pub fn bind_with_context(cx: &Context, context: ContextHandle<UringContext>, addr: SocketAddr) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        Ok(Self {
            listener: Arc::new(listener),
            context,
            scheduler: cx.scheduler().clone(),
        })
    }

    /// Returns the local bound socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accepts one incoming TCP connection.
    pub async fn accept(&self) -> io::Result<(UringTcpStream, SocketAddr)> {
        let listener = Arc::clone(&self.listener);
        let (stream, peer) = self
            .scheduler
            .spawn_blocking(move || listener.accept())
            .await
            .map_err(io::Error::other)??;
        Ok((
            UringTcpStream {
                stream: Arc::new(stream),
                context: self.context.clone(),
            },
            peer,
        ))
    }
}

/// Async TCP stream supporting all 4 `io_uring` modes:
/// - `Read`/`Write` (auto-selecting `READ_FIXED`/`WRITE_FIXED` when backed by
///   `PinnedSlabPool`, else `READV`/`WRITEV`)
/// - [`recv_pbuf_ring`](Self::recv_pbuf_ring) (`IOSQE_BUFFER_SELECT` + `RawBlockHeader`)
/// - [`send_zc`](Self::send_zc) (`IORING_OP_SEND_ZC` two-stage `F_MORE` + `F_NOTIF` + `MemoryGuard`)
#[derive(Clone, Debug)]
pub struct UringTcpStream {
    stream: Arc<TcpStream>,
    context: ContextHandle<UringContext>,
}

impl UringTcpStream {
    /// Connects asynchronously to `addr`.
    pub async fn connect(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = UringContext::from_task(cx)?;
        Self::connect_with_context(cx, context, addr).await
    }

    /// Connects using an explicit [`ContextHandle<UringContext>`].
    pub async fn connect_with_context(cx: &Context, context: ContextHandle<UringContext>, addr: SocketAddr) -> io::Result<Self> {
        let stream = cx
            .scheduler()
            .spawn_blocking(move || TcpStream::connect(addr))
            .await
            .map_err(io::Error::other)??;
        Ok(Self {
            stream: Arc::new(stream),
            context,
        })
    }

    /// Enables or disables `TCP_NODELAY`.
    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        self.stream.set_nodelay(nodelay)
    }

    /// Shuts down the write half.
    pub fn shutdown_write(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Write)
    }

    /// Mode 3 (`PBUF_RING`): receives into a kernel-owned provided buffer slot
    /// backed by [`RawBlockHeader`](bytesbuf::RawBlockHeader), returning a
    /// zero-allocation [`BytesView`] that auto-re-provides its slot on drop!
    pub async fn recv_pbuf_ring(&self) -> io::Result<BytesView> {
        let shared = Arc::clone(self.context.shared()?);
        let mut pbuf = shared
            .pbuf_ring
            .try_acquire_buf()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "PBUF_RING exhausted"))?;
        let user_data = shared.next_id();
        let cap = pbuf.remaining_capacity();
        let ptr_addr = pbuf.first_unfilled_slice().as_mut_ptr().addr();
        let guard = pbuf.extend_lifetime();
        shared.register_inflight(user_data, Some(guard), Some(pbuf));

        let stream = Arc::clone(&self.stream);
        let shared_bg = Arc::clone(&shared);
        shared.submit_iowq(move || {
            let mut s = &*stream;
            let raw_ptr: *mut std::mem::MaybeUninit<u8> = std::ptr::with_exposed_provenance_mut(ptr_addr);
            // SAFETY: `raw_ptr` points to the exclusively owned `PBUF_RING` slot pinned by `guard`.
            let slice = unsafe { std::slice::from_raw_parts_mut(raw_ptr, cap) };
            let dst = zero_uninit_slice(slice);
            let res = match s.read(dst) {
                Ok(n) => i32::try_from(n).unwrap_or(i32::MAX),
                Err(e) => -e.raw_os_error().unwrap_or(5),
            };
            shared_bg.stats.pbuf_ring_recvs.fetch_add(1, Ordering::Relaxed);
            shared_bg.push_cqe(UringCqe {
                user_data,
                res,
                flags: IORING_CQE_F_BUFFER,
            });
        });

        let (n, maybe_buf) = UringOpFuture::new(shared, user_data).await?;
        let mut buf = maybe_buf.ok_or_else(|| io::Error::other("missing PBUF_RING buffer"))?;
        // SAFETY: Kernel initialized `n` bytes in `buf`.
        unsafe {
            buf.advance(n);
        }
        Ok(buf.into_view())
    }

    /// Mode 4 (`SEND_ZC`): submits a two-stage zero-copy send (`F_MORE` + `F_NOTIF`).
    ///
    /// Returns as soon as stage-1 (`IORING_CQE_F_MORE`) completes, while the
    /// ring retains `data.extend_lifetime()` (`MemoryGuard`) until stage-2
    /// (`IORING_CQE_F_NOTIF`) arrives (either in the same batch or a later batch
    /// depending on [`SendZcOrder`]).
    pub async fn send_zc(&self, data: BytesView) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let shared = Arc::clone(self.context.shared()?);
        let user_data = shared.next_id();
        // Pin all payload blocks with non-generic `MemoryGuard` until stage-2 `F_NOTIF`!
        let guard = data.extend_lifetime();
        shared.register_inflight(user_data, Some(guard), None);

        let stream = Arc::clone(&self.stream);
        let shared_bg = Arc::clone(&shared);
        let order = shared.options.send_zc_order;
        shared.submit_iowq(move || {
            let mut s = &*stream;
            let mut total = 0usize;
            let mut err_code: Option<i32> = None;
            for slice in data.slices() {
                if slice.is_empty() {
                    continue;
                }
                match s.write_all(slice) {
                    Ok(()) => total += slice.len(),
                    Err(e) => {
                        err_code = Some(-e.raw_os_error().unwrap_or(5));
                        break;
                    }
                }
            }
            let res = err_code.unwrap_or_else(|| i32::try_from(total).unwrap_or(i32::MAX));
            // Stage 1 CQE: IORING_CQE_F_MORE (MemoryGuard stays pinned!)
            shared_bg.push_cqe(UringCqe {
                user_data,
                res,
                flags: IORING_CQE_F_MORE,
            });
            // Stage 2 CQE: IORING_CQE_F_NOTIF (releases MemoryGuard!)
            let notif = UringCqe {
                user_data,
                res: 0,
                flags: IORING_CQE_F_NOTIF,
            };
            match order {
                SendZcOrder::SameBatch => shared_bg.push_cqe(notif),
                SendZcOrder::SeparateBatch => shared_bg.push_deferred_notif(notif),
            }
        });

        let (n, _) = UringOpFuture::new(shared, user_data).await?;
        Ok(n)
    }

    async fn read_into_impl<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        if len == 0 {
            return Ok((0, into));
        }
        let shared = Arc::clone(self.context.shared()?);
        if into.remaining_capacity() == 0 {
            into.reserve(len);
        }
        let (ptr_addr, cap) = {
            let unfilled = into.first_unfilled_slice();
            (unfilled.as_mut_ptr().addr(), unfilled.len().min(len))
        };
        let is_fixed = shared
            .fixed_registry
            .lookup(std::ptr::with_exposed_provenance(ptr_addr), cap)
            .is_some();

        let user_data = shared.next_id();
        let guard = into.extend_lifetime();
        shared.register_inflight(user_data, Some(guard), None);

        let stream = Arc::clone(&self.stream);
        let shared_bg = Arc::clone(&shared);
        shared.submit_iowq(move || {
            let mut s = &*stream;
            let raw_ptr: *mut std::mem::MaybeUninit<u8> = std::ptr::with_exposed_provenance_mut(ptr_addr);
            // SAFETY: `raw_ptr..raw_ptr + cap` is pinned by `guard` inside the ring's in-flight table.
            let slice = unsafe { std::slice::from_raw_parts_mut(raw_ptr, cap) };
            let dst = zero_uninit_slice(slice);
            let res = match s.read(dst) {
                Ok(n) => i32::try_from(n).unwrap_or(i32::MAX),
                Err(e) => -e.raw_os_error().unwrap_or(5),
            };
            if is_fixed {
                shared_bg.stats.fixed_ops.fetch_add(1, Ordering::Relaxed);
            } else {
                shared_bg.stats.vectored_ops.fetch_add(1, Ordering::Relaxed);
            }
            shared_bg.push_cqe(UringCqe { user_data, res, flags: 0 });
        });

        let (n, _) = UringOpFuture::new(shared, user_data).await?;
        // SAFETY: Kernel initialized `n` bytes in `into`'s first unfilled slice.
        unsafe {
            into.advance(n);
        }
        Ok((n, into))
    }

    async fn write_view_impl(&self, data: BytesView) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let shared = Arc::clone(self.context.shared()?);
        let all_fixed = data
            .slices()
            .all(|s| s.is_empty() || shared.fixed_registry.lookup(s.as_ptr(), s.len()).is_some());

        let user_data = shared.next_id();
        let guard = data.extend_lifetime();
        shared.register_inflight(user_data, Some(guard), None);

        let stream = Arc::clone(&self.stream);
        let shared_bg = Arc::clone(&shared);
        shared.submit_iowq(move || {
            let mut s = &*stream;
            let mut view = data;
            let mut total = 0usize;
            let mut err_code = None;
            while !view.is_empty() {
                let mut iov = [IoSlice::new(&[]); 16];
                let mut count = 0;
                for sl in view.slices() {
                    if count == iov.len() {
                        break;
                    }
                    if !sl.is_empty() {
                        iov[count] = IoSlice::new(sl);
                        count += 1;
                    }
                }
                if count == 0 {
                    break;
                }
                let wr = if count == 1 { s.write(&iov[0]) } else { s.write_vectored(&iov[..count]) };
                match wr {
                    Ok(0) => {
                        err_code = Some(-32);
                        break;
                    }
                    Ok(n) => {
                        total += n;
                        view.advance(n);
                    }
                    Err(e) => {
                        err_code = Some(-e.raw_os_error().unwrap_or(5));
                        break;
                    }
                }
            }
            if all_fixed {
                shared_bg.stats.fixed_ops.fetch_add(1, Ordering::Relaxed);
            } else {
                shared_bg.stats.vectored_ops.fetch_add(1, Ordering::Relaxed);
            }
            let res = err_code.unwrap_or_else(|| i32::try_from(total).unwrap_or(i32::MAX));
            shared_bg.push_cqe(UringCqe { user_data, res, flags: 0 });
        });

        let _ = UringOpFuture::new(shared, user_data).await?;
        Ok(())
    }
}

impl Read for UringTcpStream {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        self.read_into_impl(len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        self.read_into_impl(DEFAULT_READ_CHUNK, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        let buf = BytesBuf::with_capacity(DEFAULT_READ_CHUNK);
        let (_, buf) = self.read_into_impl(DEFAULT_READ_CHUNK, buf).await?;
        Ok(buf)
    }
}

impl Write for UringTcpStream {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        self.write_view_impl(data).await
    }
}

/// Async UDP socket integrated with [`UringContext`].
#[derive(Clone, Debug)]
pub struct UringUdpSocket {
    socket: Arc<UdpSocket>,
    context: ContextHandle<UringContext>,
    scheduler: arty::task::Scheduler,
}

impl UringUdpSocket {
    /// Binds a UDP socket on `addr`.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = UringContext::from_task(cx)?;
        let socket = UdpSocket::bind(addr)?;
        Ok(Self {
            socket: Arc::new(socket),
            context,
            scheduler: cx.scheduler().clone(),
        })
    }

    /// Returns the local bound socket address.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Sends one datagram to `target` (tracking `WRITE_FIXED` vs `WRITEV` via `SlabRegistry`).
    pub async fn send_to(&self, data: BytesView, target: SocketAddr) -> io::Result<usize> {
        let shared = Arc::clone(self.context.shared()?);
        let is_fixed = data.slices().len() == 1
            && shared
                .fixed_registry
                .lookup(data.first_slice().as_ptr(), data.first_slice().len())
                .is_some();
        let socket = Arc::clone(&self.socket);
        let shared_bg = Arc::clone(&shared);
        let user_data = shared.next_id();
        let guard = data.extend_lifetime();
        shared.register_inflight(user_data, Some(guard), None);

        shared.submit_iowq(move || {
            let owned;
            let payload: &[u8] = if data.slices().len() <= 1 {
                data.first_slice()
            } else {
                owned = data.to_vec();
                &owned
            };
            let res = match socket.send_to(payload, target) {
                Ok(n) => i32::try_from(n).unwrap_or(i32::MAX),
                Err(e) => -e.raw_os_error().unwrap_or(5),
            };
            if is_fixed {
                shared_bg.stats.fixed_ops.fetch_add(1, Ordering::Relaxed);
            } else {
                shared_bg.stats.vectored_ops.fetch_add(1, Ordering::Relaxed);
            }
            shared_bg.push_cqe(UringCqe { user_data, res, flags: 0 });
        });

        let (n, _) = UringOpFuture::new(shared, user_data).await?;
        Ok(n)
    }

    /// Receives one datagram into a `PBUF_RING` slot (`RawBlockHeader`) zero-alloc.
    pub async fn recv_from_pbuf_ring(&self) -> io::Result<(BytesView, SocketAddr)> {
        let shared = Arc::clone(self.context.shared()?);
        let mut pbuf = shared
            .pbuf_ring
            .try_acquire_buf()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "PBUF_RING exhausted"))?;
        let cap = pbuf.remaining_capacity();
        let socket = Arc::clone(&self.socket);
        let (n, peer, mut pbuf) = self
            .scheduler
            .spawn_blocking(move || {
                let dst = zero_uninit_slice(&mut pbuf.first_unfilled_slice()[..cap]);
                let (n, peer) = socket.recv_from(dst)?;
                Ok::<_, io::Error>((n, peer, pbuf))
            })
            .await
            .map_err(io::Error::other)??;
        shared.stats.pbuf_ring_recvs.fetch_add(1, Ordering::Relaxed);
        // SAFETY: `recv_from` initialized `n` bytes in `pbuf`.
        unsafe {
            pbuf.advance(n);
        }
        Ok((pbuf.into_view(), peer))
    }
}

/// Async positioned File handle integrated with [`UringContext`] (`READ_FIXED`/`WRITE_FIXED`
/// when buffers belong to the registered `PinnedSlabPool`, else `READV`/`WRITEV`).
#[derive(Clone, Debug)]
pub struct UringFile {
    file: Arc<File>,
    context: ContextHandle<UringContext>,
}

impl UringFile {
    /// Opens a file with the given [`OpenOptions`].
    pub fn open(cx: &Context, path: impl AsRef<Path>, opts: &OpenOptions) -> io::Result<Self> {
        let context = UringContext::from_task(cx)?;
        Self::open_with_context(cx, context, path, opts)
    }

    /// Opens a file with an explicit [`ContextHandle<UringContext>`].
    pub fn open_with_context(
        _cx: &Context,
        context: ContextHandle<UringContext>,
        path: impl AsRef<Path>,
        opts: &OpenOptions,
    ) -> io::Result<Self> {
        let file = opts.open(path)?;
        Ok(Self {
            file: Arc::new(file),
            context,
        })
    }

    /// Reads up to `len` bytes at `offset` into `into` (`READ_FIXED` if `into` is backed by
    /// the registered `PinnedSlabPool`, else `READV`).
    pub async fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        let shared = Arc::clone(self.context.shared()?);
        if into.remaining_capacity() < len {
            into.reserve(len);
        }
        let (ptr_addr, cap) = {
            let unfilled = into.first_unfilled_slice();
            (unfilled.as_mut_ptr().addr(), unfilled.len().min(len))
        };
        let is_fixed = shared
            .fixed_registry
            .lookup(std::ptr::with_exposed_provenance(ptr_addr), cap)
            .is_some();
        let user_data = shared.next_id();
        let guard = into.extend_lifetime();
        shared.register_inflight(user_data, Some(guard), None);

        let file = Arc::clone(&self.file);
        let shared_bg = Arc::clone(&shared);
        shared.submit_iowq(move || {
            let raw_ptr: *mut std::mem::MaybeUninit<u8> = std::ptr::with_exposed_provenance_mut(ptr_addr);
            // SAFETY: `raw_ptr..raw_ptr + cap` is pinned by `guard` inside the ring's in-flight table.
            let slice = unsafe { std::slice::from_raw_parts_mut(raw_ptr, cap) };
            let dst = zero_uninit_slice(slice);
            let res = match read_at_os(&file, offset, dst) {
                Ok(n) => i32::try_from(n).unwrap_or(i32::MAX),
                Err(e) => -e.raw_os_error().unwrap_or(5),
            };
            if is_fixed {
                shared_bg.stats.fixed_ops.fetch_add(1, Ordering::Relaxed);
            } else {
                shared_bg.stats.vectored_ops.fetch_add(1, Ordering::Relaxed);
            }
            shared_bg.push_cqe(UringCqe { user_data, res, flags: 0 });
        });

        let (n, _) = UringOpFuture::new(shared, user_data).await?;
        // SAFETY: OS initialized `n` bytes in `into`.
        unsafe {
            into.advance(n);
        }
        Ok((n, into))
    }

    /// Writes `data` at `offset` (`WRITE_FIXED` when registered in `SlabRegistry`, else `WRITEV`).
    pub async fn write_at(&self, mut offset: u64, data: BytesView) -> io::Result<usize> {
        let shared = Arc::clone(self.context.shared()?);
        let all_fixed = data
            .slices()
            .all(|s| s.is_empty() || shared.fixed_registry.lookup(s.as_ptr(), s.len()).is_some());
        let user_data = shared.next_id();
        let guard = data.extend_lifetime();
        shared.register_inflight(user_data, Some(guard), None);

        let file = Arc::clone(&self.file);
        let shared_bg = Arc::clone(&shared);
        shared.submit_iowq(move || {
            let mut total = 0usize;
            let mut err_code = None;
            for sl in data.slices() {
                let mut rem = sl;
                while !rem.is_empty() {
                    match write_at_os(&file, offset, rem) {
                        Ok(0) => {
                            err_code = Some(-28);
                            break;
                        }
                        Ok(n) => {
                            offset += n as u64;
                            total += n;
                            rem = &rem[n..];
                        }
                        Err(e) => {
                            err_code = Some(-e.raw_os_error().unwrap_or(5));
                            break;
                        }
                    }
                }
                if err_code.is_some() {
                    break;
                }
            }
            if all_fixed {
                shared_bg.stats.fixed_ops.fetch_add(1, Ordering::Relaxed);
            } else {
                shared_bg.stats.vectored_ops.fetch_add(1, Ordering::Relaxed);
            }
            let res = err_code.unwrap_or_else(|| i32::try_from(total).unwrap_or(i32::MAX));
            shared_bg.push_cqe(UringCqe { user_data, res, flags: 0 });
        });

        let (n, _) = UringOpFuture::new(shared, user_data).await?;
        Ok(n)
    }
}

#[cfg(windows)]
fn read_at_os(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt as _;
    file.seek_read(buf, offset)
}

#[cfg(unix)]
fn read_at_os(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    file.read_at(buf, offset)
}

#[cfg(windows)]
fn write_at_os(file: &File, offset: u64, buf: &[u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt as _;
    file.seek_write(buf, offset)
}

#[cfg(unix)]
fn write_at_os(file: &File, offset: u64, buf: &[u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    file.write_at(buf, offset)
}
