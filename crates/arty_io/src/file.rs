// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified cross-platform async positioned File I/O.

use std::alloc::Allocator;
use std::fs::OpenOptions as StdOpenOptions;
use std::io;
use std::path::Path;

use arty::task::Context;
use bytesbuf::{BytesBuf, BytesView};

use crate::arch::mio_readiness::BlockingFile;
#[cfg(windows)]
use crate::arch::windows::iocp::IocpFile;
#[cfg(windows)]
use crate::arch::windows::ioring::IoRingFile;
use crate::config_impl::{DirectIo, FileBackend};

#[derive(Debug)]
enum FileInner {
    #[cfg(windows)]
    IoRing(IoRingFile),
    #[cfg(windows)]
    Iocp(IocpFile),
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
    pub(crate) backend: FileBackend,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenOptions {
    /// Creates a blank set of file open options.
    ///
    /// All flags start `false`, using `FileBackend::Auto` and buffered I/O.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            read: false,
            write: false,
            create: false,
            truncate: false,
            direct_io: DirectIo::Off,
            backend: FileBackend::Auto,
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

    /// Overrides the [`FileBackend`] for this specific file handle.
    #[must_use]
    pub const fn backend(mut self, backend: FileBackend) -> Self {
        self.backend = backend;
        self
    }

    /// Opens the file at `path` using these options.
    pub fn open(self, cx: &Context, path: impl AsRef<Path>) -> io::Result<File> {
        File::open(cx, path, self)
    }
}

/// Unified async positioned file handle.
///
/// On Windows 11 with [`FileBackend::Auto`] (or [`FileBackend::IoRing`]),
/// [`File::read_at_any`] reads straight into a pre-registered slot of the
/// worker's shared [`PinnedSlabPool`](crate::pool::PinnedSlabPool) so passing
/// the returned [`BytesView`] to a RIO [`TcpStream`](crate::net::TcpStream) performs
/// verified Disk -> Network zero-copy automatically!
#[derive(Debug)]
pub struct File {
    inner: FileInner,
}

impl File {
    /// Opens a file with the given [`OpenOptions`].
    pub fn open(cx: &Context, path: impl AsRef<Path>, opts: OpenOptions) -> io::Result<Self> {
        let path = path.as_ref();
        let backend = if opts.direct_io == DirectIo::Require && opts.backend == FileBackend::Auto {
            // Direct 4 KiB unbuffered DMA is handled natively by IOCP on Windows.
            #[cfg(windows)]
            {
                FileBackend::Iocp
            }
            #[cfg(not(windows))]
            {
                FileBackend::BlockingPool
            }
        } else if opts.backend == FileBackend::Auto {
            crate::config::active_backends(cx)?.file
        } else {
            opts.backend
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
                let mut std_opts = StdOpenOptions::new();
                std_opts
                    .read(opts.read)
                    .write(opts.write)
                    .create(opts.create)
                    .truncate(opts.truncate);
                FileInner::BlockingPool(BlockingFile::open(cx, path, &std_opts)?)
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

        Ok(Self { inner })
    }

    /// Returns the concrete [`FileBackend`] backing this file handle.
    #[must_use]
    pub const fn backend(&self) -> FileBackend {
        match &self.inner {
            #[cfg(windows)]
            FileInner::IoRing(_) => FileBackend::IoRing,
            #[cfg(windows)]
            FileInner::Iocp(_) => FileBackend::Iocp,
            FileInner::BlockingPool(_) => FileBackend::BlockingPool,
        }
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
            FileInner::IoRing(f) => f.read_at(offset, len, into),
            #[cfg(windows)]
            FileInner::Iocp(f) => f.read_at(offset, len, into).await,
            FileInner::BlockingPool(f) => f.read_at(offset, len, into).await,
        }
    }

    /// Reads up to `len` bytes at `offset` into a [`BytesView`].
    ///
    /// Uses a driver-selected buffer. On Windows 11 `IoRing` v3, allocates directly from the
    /// shared registered [`PinnedSlabPool`](crate::pool::PinnedSlabPool) so the returned
    /// [`BytesView`] can be written zero-copy straight to a RIO [`TcpStream`](crate::net::TcpStream)!
    pub async fn read_at_any(&self, offset: u64, len: usize) -> io::Result<BytesView> {
        match &self.inner {
            #[cfg(windows)]
            FileInner::IoRing(f) => Ok(f.read_into_slab(offset, len)?.into_view()),
            #[cfg(windows)]
            FileInner::Iocp(f) => {
                let (_, buf) = f.read_at(offset, len, BytesBuf::with_capacity(len)).await?;
                Ok(buf.into_view())
            }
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
            FileInner::IoRing(f) => f.write_at(offset, &data),
            #[cfg(windows)]
            FileInner::Iocp(f) => f.write_at(offset, data).await,
            FileInner::BlockingPool(f) => f.write_at(offset, data).await,
        }
    }
}
