// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async positioned File I/O.

use std::alloc::Allocator;
use std::fs::OpenOptions as StdOpenOptions;
use std::io;
use std::path::Path;

use arty::task::Context;
use bytesbuf::alloc::BufferAllocator;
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
    /// Bypasses the OS page cache; pair with sector-aligned buffers via
    /// [`File::read_at_into`] for zero-copy disk transfers.
    ///
    /// # Platform notes
    ///
    /// *Platform-specific behavior below is informational and may change in future releases.*
    ///
    /// Uses `FILE_FLAG_NO_BUFFERING` on Windows and `O_DIRECT` on Linux.
    #[must_use]
    pub const fn direct_io(mut self, policy: DirectIo) -> Self {
        self.direct_io = policy;
        self
    }
}

/// Async file supporting positioned and sequential I/O.
///
/// # Choosing a method
///
/// * **Random-access or concurrent reads (`&self`)** — prefer [`read_at`](Self::read_at) so
///   the runtime picks the best backing buffer (avoiding extra copies when forwarding data to
///   the network). Use [`read_at_into`](Self::read_at_into) when you need a specific destination
///   buffer, custom allocator, or page-aligned buffer for [`DirectIo`].
/// * **Random-access or concurrent writes (`&self`)** — use [`write_at`](Self::write_at).
///   Positioned methods never modify the sequential cursor and can be called concurrently on a
///   shared `&File`.
/// * **Sequential stream I/O (`&mut self`)** — use [`bytesbuf_io::Read`] and
///   [`bytesbuf_io::Write`] (with [`position`](Self::position) /
///   [`set_position`](Self::set_position)). Prefer [`Read::read`] over [`Read::read_into`]
///   unless appending into an existing buffer.
///
/// # Platform notes
///
/// *Platform-specific behavior below is informational and may change in future releases.*
///
/// On Windows 11 (`IoRing`) and Linux (`io_uring`), [`read_at`](Self::read_at) and
/// [`Read::read`] allocate directly from the runtime's shared registered
/// [`PinnedSlabPool`](crate::pool::PinnedSlabPool), enabling zero-copy disk-to-network writes.
#[derive(Debug)]
pub struct File {
    inner: FileInner,
    pos: u64,
}

impl File {
    /// Opens a file with the given [`OpenOptions`].
    pub fn open(cx: &Context, path: impl AsRef<Path>, opts: OpenOptions) -> io::Result<Self> {
        let path = path.as_ref();
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt as _;
            if path.as_os_str().encode_wide().any(|u| u == 0) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "file path contains an interior NUL character",
                ));
            }
        }
        let resolved = crate::resolved_file_backend(cx)?;
        #[cfg(windows)]
        let backend = if opts.direct_io == DirectIo::Require && resolved == FileBackend::IoRing {
            FileBackend::Iocp
        } else {
            resolved
        };
        #[cfg(not(windows))]
        let backend = resolved;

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
                if opts.direct_io == DirectIo::Require {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "DirectIo::Require is not supported on FileBackend::BlockingPool",
                    ));
                }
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
                if opts.direct_io == DirectIo::Require {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "DirectIo::Require is not supported on FileBackend::BlockingPool",
                    ));
                }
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

    /// Returns the preferred allocator for buffers written to this file.
    ///
    /// Returns a slab-backed [`BufferAllocator`] carrying the worker TX pool's slot size
    /// on registered backends (`IoRing`, Linux `io_uring`), and [`BufferAllocator::global()`]
    /// on `Iocp` and `BlockingPool`.
    #[must_use]
    pub fn tx_allocator(&self) -> BufferAllocator {
        match &self.inner {
            #[cfg(windows)]
            FileInner::IoRing(f) => f.tx_allocator(),
            #[cfg(target_os = "linux")]
            FileInner::IoUring(f) => f.tx_allocator(),
            #[cfg(windows)]
            FileInner::Iocp(_) => BufferAllocator::global(),
            FileInner::BlockingPool(_) => BufferAllocator::global(),
        }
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

    /// Reads up to `len` bytes at `offset` into a new [`BytesView`].
    ///
    /// Preferred default for positioned reads: lets the runtime choose an optimal buffer
    /// (such as a registered slab slot) and leaves the sequential cursor unchanged. Returns
    /// an empty view at or past EOF.
    pub async fn read_at(&self, offset: u64, len: usize) -> io::Result<BytesView> {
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

    /// Reads up to `len` bytes at `offset` into `into`.
    ///
    /// Use when you need to append into an existing [`BytesBuf`], use a custom [`Allocator`],
    /// or supply an aligned buffer for [`DirectIo`]. Leaves the sequential cursor unchanged.
    pub async fn read_at_into<A: Allocator + Clone + Send + 'static>(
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

    async fn read(&mut self) -> Result<BytesBuf, Self::Error> {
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

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Self::Error> {
        self.read_at_most_into(DEFAULT_READ_CHUNK_SIZE, into).await
    }

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error> {
        let (n, buf) = self.read_at_into(self.pos, len, into).await?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok((n, buf))
    }
}

impl Write for File {
    type Error = io::Error;

    #[inline]
    fn tx_allocator(&self) -> BufferAllocator {
        Self::tx_allocator(self)
    }

    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error> {
        let n = self.write_at(self.pos, data).await?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(())
    }
}
