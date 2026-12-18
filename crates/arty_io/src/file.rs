// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async positioned File I/O.

use std::alloc::Allocator;
use std::fs::OpenOptions as StdOpenOptions;
use std::io;
use std::path::Path;

use arty::task::Context;
use bytesbuf::{BytesBuf, BytesView};
use bytesbuf_io::{Read, Write};

#[cfg(target_os = "linux")]
use crate::arch::linux::uring::UringFile;
use crate::arch::mio_readiness::BlockingFile;
#[cfg(windows)]
use crate::arch::windows::iocp::IocpFile;
#[cfg(windows)]
use crate::arch::windows::ioring::IoRingFile;
use crate::config_impl::{DEFAULT_READ_CHUNK_SIZE, DirectIo, FileBackend};

#[derive(Debug)]
enum FileInner {
    #[cfg(windows)]
    IoRing(IoRingFile),
    #[cfg(windows)]
    Iocp(IocpFile),
    #[cfg(target_os = "linux")]
    IoUring(UringFile),
    BlockingPool(BlockingFile),
}

/// Options and flags configuring how a [`File`] is opened.
#[derive(Clone, Copy, Debug)]
#[expect(clippy::struct_excessive_bools, reason = "standard file open flags mirror std::fs::OpenOptions")]
pub struct OpenOptions {
    pub(crate) read: bool,
    pub(crate) write: bool,
    pub(crate) create: bool,
    pub(crate) truncate: bool,
    pub(crate) direct_io: DirectIo,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenOptions {
    /// Creates a blank set of file open options.
    ///
    /// All flags start `false` with buffered I/O enabled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            read: false,
            write: false,
            create: false,
            truncate: false,
            direct_io: DirectIo::Off,
        }
    }

    /// Sets the option for read access.
    #[must_use]
    pub const fn read(mut self, read: bool) -> Self {
        self.read = read;
        self
    }

    /// Sets the option for write access.
    #[must_use]
    pub const fn write(mut self, write: bool) -> Self {
        self.write = write;
        self
    }

    /// Sets whether to create the file if missing.
    #[must_use]
    pub const fn create(mut self, create: bool) -> Self {
        self.create = create;
        self
    }

    /// Sets the option for truncating a previous file.
    #[must_use]
    pub const fn truncate(mut self, truncate: bool) -> Self {
        self.truncate = truncate;
        self
    }

    /// Configures unbuffered direct-DMA file I/O.
    ///
    /// Uses `FILE_FLAG_NO_BUFFERING` on Windows.
    #[must_use]
    pub const fn direct_io(mut self, policy: DirectIo) -> Self {
        self.direct_io = policy;
        self
    }
}

/// Async file supporting positioned and sequential I/O.
///
/// Implements [`bytesbuf_io::Read`] and [`bytesbuf_io::Write`] using an internal byte cursor
/// (controlled via [`position`](Self::position) and [`set_position`](Self::set_position)),
/// as well as stateless positioned [`read_at`](Self::read_at), [`read_at_any`](Self::read_at_any),
/// and [`write_at`](Self::write_at) methods that leave the cursor unchanged.
///
/// On Windows 11 `IoRing`, [`read_at_any`](Self::read_at_any) and [`Read::read_any`] read
/// straight into a registered slot of the runtime's shared [`PinnedSlabPool`](crate::pool::PinnedSlabPool)
/// so writing the returned bytes to a RIO [`TcpStream`](crate::net::TcpStream) is zero-copy.
#[derive(Debug)]
pub struct File {
    inner: FileInner,
    pos: u64,
}

impl File {
    /// Opens a file with the given [`OpenOptions`].
    pub fn open(cx: &Context, path: impl AsRef<Path>, opts: OpenOptions) -> io::Result<Self> {
        let path = path.as_ref();
        let backend = if opts.direct_io == DirectIo::Require {
            #[cfg(windows)]
            {
                FileBackend::Iocp
            }
            #[cfg(target_os = "linux")]
            {
                crate::resolved_file_backend(cx)?
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                FileBackend::BlockingPool
            }
        } else {
            crate::resolved_file_backend(cx)?
        };

        let inner = match backend {
            #[cfg(windows)]
            FileBackend::IoRing => {
                let win = crate::arch::windows::windows_context(cx)?;
                let engine = win.shared()?.ioring()?;
                FileInner::IoRing(IoRingFile::open(engine, path, opts)?)
            }
            #[cfg(windows)]
            FileBackend::Iocp | FileBackend::Auto => {
                let win = crate::arch::windows::windows_context(cx)?;
                FileInner::Iocp(IocpFile::open(win, path, opts)?)
            }
            FileBackend::BlockingPool => {
                let mut std_opts = StdOpenOptions::new();
                std_opts
                    .read(opts.read)
                    .write(opts.write)
                    .create(opts.create)
                    .truncate(opts.truncate);
                FileInner::BlockingPool(BlockingFile::open(cx, path, &std_opts)?)
            }
            #[cfg(target_os = "linux")]
            FileBackend::IoUring => {
                let lin = crate::arch::linux::linux_context(cx)?;
                FileInner::IoUring(UringFile::open(lin.uring()?, path, opts)?)
            }
            #[cfg(not(windows))]
            FileBackend::Auto => {
                let mut std_opts = StdOpenOptions::new();
                std_opts
                    .read(opts.read)
                    .write(opts.write)
                    .create(opts.create)
                    .truncate(opts.truncate);
                FileInner::BlockingPool(BlockingFile::open(cx, path, &std_opts)?)
            }
        };

        Ok(Self { inner, pos: 0 })
    }

    /// Returns the current sequential read/write cursor offset.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.pos
    }

    /// Sets the sequential read/write cursor offset.
    pub const fn set_position(&mut self, offset: u64) {
        self.pos = offset;
    }

    /// Reads up to `len` bytes at `offset` into `into`.
    pub async fn read_at<A: Allocator + Clone + Send + 'static>(
        &self,
        offset: u64,
        len: usize,
        into: BytesBuf<A>,
    ) -> io::Result<(usize, BytesBuf<A>)> {
        match &self.inner {
            #[cfg(windows)]
            FileInner::IoRing(f) => f.read_at(offset, len, into).await,
            #[cfg(windows)]
            FileInner::Iocp(f) => f.read_at(offset, len, into).await,
            #[cfg(target_os = "linux")]
            FileInner::IoUring(f) => f.read_at(offset, len, into).await,
            FileInner::BlockingPool(f) => f.read_at(offset, len, into).await,
        }
    }

    /// Reads up to `len` bytes at `offset` into a [`BytesView`].
    ///
    /// Uses a driver-selected buffer. On Windows 11 `IoRing` v3 and Linux `io_uring`,
    /// allocates directly from the shared registered [`PinnedSlabPool`](crate::pool::PinnedSlabPool).
    pub async fn read_at_any(&self, offset: u64, len: usize) -> io::Result<BytesView> {
        match &self.inner {
            #[cfg(windows)]
            FileInner::IoRing(f) => Ok(f.read_into_slab(offset, len).await?.into_view()),
            #[cfg(windows)]
            FileInner::Iocp(f) => {
                let (_, buf) = f.read_at(offset, len, BytesBuf::with_capacity(len)).await?;
                Ok(buf.into_view())
            }
            #[cfg(target_os = "linux")]
            FileInner::IoUring(f) => Ok(f.read_into_slab(offset, len).await?.into_view()),
            FileInner::BlockingPool(f) => {
                let (_, buf) = f.read_at(offset, len, BytesBuf::with_capacity(len)).await?;
                Ok(buf.into_view())
            }
        }
    }

    /// Writes all slices of `data` starting at `offset`.
    pub async fn write_at(&self, offset: u64, data: BytesView) -> io::Result<usize> {
        match &self.inner {
            #[cfg(windows)]
            FileInner::IoRing(f) => f.write_at(offset, data).await,
            #[cfg(windows)]
            FileInner::Iocp(f) => f.write_at(offset, data).await,
            #[cfg(target_os = "linux")]
            FileInner::IoUring(f) => f.write_at(offset, data).await,
            FileInner::BlockingPool(f) => f.write_at(offset, data).await,
        }
    }
}

impl Read for File {
    type Error = io::Error;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        let (n, buf) = self.read_at(self.pos, len, into).await?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok((n, buf))
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        self.read_at_most_into(DEFAULT_READ_CHUNK_SIZE, into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error> {
        let buf = match &self.inner {
            #[cfg(windows)]
            FileInner::IoRing(f) => f.read_into_slab(self.pos, DEFAULT_READ_CHUNK_SIZE).await?,
            #[cfg(windows)]
            FileInner::Iocp(f) => {
                f.read_at(self.pos, DEFAULT_READ_CHUNK_SIZE, BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE))
                    .await?
                    .1
            }
            #[cfg(target_os = "linux")]
            FileInner::IoUring(f) => f.read_into_slab(self.pos, DEFAULT_READ_CHUNK_SIZE).await?,
            FileInner::BlockingPool(f) => {
                f.read_at(self.pos, DEFAULT_READ_CHUNK_SIZE, BytesBuf::with_capacity(DEFAULT_READ_CHUNK_SIZE))
                    .await?
                    .1
            }
        };
        self.pos = self.pos.saturating_add(buf.len() as u64);
        Ok(buf)
    }
}

impl Write for File {
    type Error = io::Error;

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        let n = self.write_at(self.pos, data).await?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(())
    }
}
