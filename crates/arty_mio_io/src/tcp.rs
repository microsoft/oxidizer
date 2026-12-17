// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Readiness TCP listener, stream, and zero-lock split halves on `arty_mio`.

use std::alloc::Allocator;
use std::future::poll_fn;
use std::io::{self, IoSlice, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr};
use std::sync::Arc;

use arty::io::ContextHandle;
use arty::task::Context;
use arty_io_slab::RecvPool;
use arty_mio::{MioContext, Registered};
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read, Write};
use mio::Interest;
use mio::net::{TcpListener as MioRawListener, TcpStream as MioRawStream};
use parking_lot::Mutex;

use crate::{DEFAULT_READ_CHUNK_SIZE, mio_context, zero_uninit_slice};

/// Async TCP listener backed by `arty_mio`.
#[derive(Debug)]
pub struct MioTcpListener {
    context: ContextHandle<MioContext>,
    registered: Registered<MioRawListener>,
    recv_pool: Option<RecvPool>,
}

impl MioTcpListener {
    /// Binds a non-blocking TCP listener on `addr` and registers it with Arty's Mio driver.
    pub fn bind(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawListener::bind(addr)?;
        let registered = context.register(raw, Interest::READABLE).map_err(io::Error::other)?;
        Ok(Self {
            context,
            registered,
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
        self.registered.source().map_err(io::Error::other)?.local_addr()
    }

    /// Accepts one incoming TCP connection.
    pub async fn accept(&mut self) -> io::Result<(MioTcpStream, SocketAddr)> {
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

/// Full-duplex async TCP stream backed by `arty_mio`.
#[derive(Debug)]
pub struct MioTcpStream {
    registered: Arc<Mutex<Registered<MioRawStream>>>,
    recv_pool: Option<RecvPool>,
}

/// Read half of a split [`MioTcpStream`].
#[derive(Debug)]
pub struct MioTcpReadHalf {
    registered: Arc<Mutex<Registered<MioRawStream>>>,
    recv_pool: Option<RecvPool>,
}

/// Write half of a split [`MioTcpStream`].
#[derive(Debug)]
pub struct MioTcpWriteHalf {
    registered: Arc<Mutex<Registered<MioRawStream>>>,
}

impl MioTcpStream {
    /// Connects asynchronously to `addr` via Arty's Mio driver.
    pub async fn connect(cx: &Context, addr: SocketAddr) -> io::Result<Self> {
        let context = mio_context(cx)?;
        let raw = MioRawStream::connect(addr)?;
        let mut registered = context
            .register(raw, Interest::READABLE | Interest::WRITABLE)
            .map_err(io::Error::other)?;

        // Wait for non-blocking connect completion.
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
            recv_pool: None,
        })
    }

    /// Attaches a zero-allocation [`RecvPool`] used by [`Read::read_any`].
    #[must_use]
    pub fn with_recv_pool(mut self, pool: RecvPool) -> Self {
        self.recv_pool = Some(pool);
        self
    }

    /// Enables or disables `TCP_NODELAY`.
    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        self.registered.lock().source().map_err(io::Error::other)?.set_nodelay(nodelay)
    }

    /// Splits the stream into independent full-duplex read and write halves.
    #[must_use]
    pub fn into_split(self) -> (MioTcpReadHalf, MioTcpWriteHalf) {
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

    /// Shuts down the write half of the TCP connection.
    pub fn shutdown_write(&self) -> io::Result<()> {
        self.registered.lock().source().map_err(io::Error::other)?.shutdown(Shutdown::Write)
    }
}

impl MioTcpWriteHalf {
    /// Shuts down the write half of the TCP connection.
    pub fn shutdown_write(&self) -> io::Result<()> {
        self.registered.lock().source().map_err(io::Error::other)?.shutdown(Shutdown::Write)
    }
}

async fn read_at_most_impl<A: Allocator + Clone + Send + 'static>(
    registered: &Mutex<Registered<MioRawStream>>,
    len: usize,
    into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    if len == 0 {
        return Ok((0, into));
    }
    let mut buf = into;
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
                // SAFETY: `dst[..n]` was written by `mio::net::TcpStream::read` (and initialized above).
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
    into: BytesBuf<A>,
) -> io::Result<(usize, BytesBuf<A>)> {
    let mut buf = into;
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

impl Read for MioTcpStream {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_at_most_impl(&self.registered, len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_more_impl(&self.registered, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        read_any_impl(&self.registered, self.recv_pool.as_ref()).await
    }
}

impl Write for MioTcpStream {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        write_impl(&self.registered, data).await
    }
}

impl Read for MioTcpReadHalf {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_at_most_impl(&self.registered, len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        read_more_impl(&self.registered, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        read_any_impl(&self.registered, self.recv_pool.as_ref()).await
    }
}

impl Write for MioTcpWriteHalf {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        write_impl(&self.registered, data).await
    }
}
