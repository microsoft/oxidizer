// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Cross-platform readiness backend (`epoll` on Linux, `kqueue` on macOS/BSD,
//! `AFD_POLL` on Windows) built on `arty_mio`, plus blocking-pool positioned File I/O.

use std::alloc::Allocator;
use std::fs::{File as StdFile, OpenOptions as StdOpenOptions};
use std::future::poll_fn;
use std::io::{self, IoSlice, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use arty::io::ContextHandle;
use arty::task::{Context, Scheduler};
use arty_mio::{MioContext, MioOptions, Registered};
use bytesbuf::{BytesBuf, BytesView};
use mio::Interest;
use mio::net::{TcpListener as MioRawListener, TcpStream as MioRawStream, UdpSocket as MioRawUdp};
use parking_lot::Mutex;

use crate::arch::zero_uninit_slice;
use crate::config::DEFAULT_READ_CHUNK_SIZE;
use crate::slab::RecvPool;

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
            recv_pool,
        })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.registered.source().map_err(io::Error::other)?.local_addr()
    }

    pub(crate) async fn accept(&mut self) -> io::Result<(MioTcpStream, SocketAddr)> {
        loop {
            match self.registered.source().map_err(io::Error::other)?.accept() {
                Ok((stream, peer)) => {
                    let registered = self
                        .context
                        .register(stream, Interest::READABLE | Interest::WRITABLE)
                        .map_err(io::Error::other)?;
                    return Ok((
                        MioTcpStream {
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
    registered: Arc<Mutex<Registered<MioRawStream>>>,
    recv_pool: Option<RecvPool>,
}

#[derive(Debug)]
pub(crate) struct MioTcpReadHalf {
    registered: Arc<Mutex<Registered<MioRawStream>>>,
    recv_pool: Option<RecvPool>,
}

#[derive(Debug)]
pub(crate) struct MioTcpWriteHalf {
    registered: Arc<Mutex<Registered<MioRawStream>>>,
}

impl MioTcpStream {
    pub(crate) async fn connect(cx: &Context, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawStream::connect(addr)?;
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
            registered: Arc::new(Mutex::new(registered)),
            recv_pool,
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
                registered: Arc::clone(&self.registered),
                recv_pool: self.recv_pool,
            },
            MioTcpWriteHalf {
                registered: self.registered,
            },
        )
    }

    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(&self.registered, len, into).await
    }

    pub(crate) async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &self,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(&self.registered, into).await
    }

    pub(crate) async fn read_any(&self) -> io::Result<BytesBuf> {
        read_any_impl(&self.registered, self.recv_pool.as_ref()).await
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(&self.registered, data).await
    }
}

impl MioTcpReadHalf {
    pub(crate) async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &self,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_at_most_impl(&self.registered, len, into).await
    }

    pub(crate) async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &self,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        read_more_impl(&self.registered, into).await
    }

    pub(crate) async fn read_any(&self) -> io::Result<BytesBuf> {
        read_any_impl(&self.registered, self.recv_pool.as_ref()).await
    }
}

impl MioTcpWriteHalf {
    pub(crate) fn shutdown_write(&self) -> io::Result<()> {
        self.registered.lock().source().map_err(io::Error::other)?.shutdown(Shutdown::Write)
    }

    pub(crate) async fn write(&self, data: BytesView) -> io::Result<()> {
        write_impl(&self.registered, data).await
    }
}

async fn read_at_most_impl<A: Allocator + Clone + Send + 'static>(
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
        let dst = zero_uninit_slice(&mut unfilled[..cap]);
        let attempt = {
            let guard = registered.lock();
            let mut src = guard.source().map_err(io::Error::other)?;
            src.read(dst)
        };
        match attempt {
            Ok(n) => {
                // SAFETY: `dst[..n]` was filled by `mio::net::TcpStream::read` (and zero-initialized above).
                unsafe {
                    buf.advance(n);
                }
                return Ok((n, buf));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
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
    registered: &Mutex<Registered<MioRawStream>>,
    mut buf: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if buf.remaining_capacity() == 0 {
        buf.reserve(DEFAULT_READ_CHUNK_SIZE);
    }
    let cap = buf.first_unfilled_slice().len();
    read_at_most_impl(registered, cap, buf).await
}

async fn read_any_impl(registered: &Mutex<Registered<MioRawStream>>, recv_pool: Option<&RecvPool>) -> io::Result<BytesBuf> {
    let buf = match recv_pool {
        Some(pool) => pool.acquire_buf_or_global(),
        None => BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE),
    };
    let (_, buf) = read_more_impl(registered, buf).await?;
    Ok(buf)
}

async fn write_impl(registered: &Mutex<Registered<MioRawStream>>, mut data: BytesView) -> io::Result<()> {
    while !data.is_empty() {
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
        let attempt = {
            let guard = registered.lock();
            let mut src = guard.source().map_err(io::Error::other)?;
            if count == 1 {
                src.write(&iovecs[0])
            } else {
                src.write_vectored(&iovecs[..count])
            }
        };
        match attempt {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "TCP write returned 0 bytes")),
            Ok(n) => data.advance(n),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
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
    registered: Registered<MioRawUdp>,
    recv_pool: Option<RecvPool>,
}

impl MioUdpSocket {
    pub(crate) fn bind(cx: &Context, addr: SocketAddr, recv_pool: Option<RecvPool>) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawUdp::bind(addr)?;
        let registered = context
            .register(raw, Interest::READABLE | Interest::WRITABLE)
            .map_err(io::Error::other)?;
        Ok(Self { registered, recv_pool })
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
