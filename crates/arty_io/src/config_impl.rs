// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime-wide configuration and backend selection policies.

/// Default read chunk size when receiving into non-pooled buffers.
pub(crate) const DEFAULT_READ_CHUNK_SIZE: usize = 64 * 1024;

const DEFAULT_SLAB_SLOT_SIZE: usize = 64 * 1024;
const DEFAULT_SLAB_SLOT_COUNT: usize = 256;

/// Selects which network I/O backend to use.
///
/// The default is [`NetBackend::Auto`], which selects the best available backend for the
/// current platform.
///
/// # Platform notes
///
/// *Platform-specific behavior below is informational and may change in future releases.*
///
/// - **Windows**: [`NetBackend::Auto`] uses native Win32 IOCP; [`NetBackend::Rio`] selects
///   Winsock Registered I/O; [`NetBackend::Readiness`] uses AFD readiness polling.
/// - **Linux**: [`NetBackend::Auto`] uses native `io_uring` when permitted at runtime and
///   falls back to `epoll` (`Readiness`).
/// - **macOS / BSD**: [`NetBackend::Auto`] and [`NetBackend::Readiness`] use `kqueue`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum NetBackend {
    /// Automatically selects the best backend for the host OS.
    #[default]
    Auto,
    /// Readiness-based I/O via `arty_mio`.
    Readiness,
    /// Native Win32 IOCP completion-based networking.
    #[cfg(windows)]
    Iocp,
    /// Native Winsock Registered I/O (RIO).
    ///
    /// Backed by the runtime's shared OS-pinned slab pool.
    #[cfg(windows)]
    Rio,
    /// Native Linux `io_uring`.
    ///
    /// Fails if blocked by seccomp or an unsupported kernel when requested explicitly.
    #[cfg(target_os = "linux")]
    IoUring,
}

/// Selects which file I/O backend to use.
///
/// The default is [`FileBackend::Auto`], which selects the best available backend for the
/// current platform.
///
/// # Platform notes
///
/// *Platform-specific behavior below is informational and may change in future releases.*
///
/// - **Windows**: [`FileBackend::Auto`] uses Windows 11 `IoRing` v3 when available and falls
///   back to overlapped Win32 IOCP.
/// - **Linux**: [`FileBackend::Auto`] uses `io_uring` when active and falls back to Arty's
///   blocking pool.
/// - **Other Unix**: [`FileBackend::Auto`] uses Arty's blocking pool.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum FileBackend {
    /// Automatically selects the best file backend for the OS.
    #[default]
    Auto,
    /// Positioned file I/O offloaded to Arty's blocking pool.
    BlockingPool,
    /// Native Win32 overlapped IOCP file I/O.
    ///
    /// Supports `DirectIo::Require` 4 KiB unbuffered DMA.
    #[cfg(windows)]
    Iocp,
    /// Native Windows 11 `IoRing` v3 file I/O.
    ///
    /// Shares the runtime's pinned slab pool for zero-copy disk-to-network transfers.
    #[cfg(windows)]
    IoRing,
    /// Native Linux `io_uring` file I/O.
    #[cfg(target_os = "linux")]
    IoUring,
}

/// Controls unbuffered / direct-DMA file I/O.
///
/// # Platform notes
///
/// *Platform-specific behavior below is informational and may change in future releases.*
///
/// Maps to `FILE_FLAG_NO_BUFFERING` on Windows and `O_DIRECT` on Unix.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DirectIo {
    /// Use ordinary OS page-cache buffered I/O (default).
    #[default]
    Off,
    /// Require direct unbuffered 4 KiB sector-aligned DMA.
    ///
    /// Unaligned read offsets/lengths automatically bounce through 4 KiB aligned DMA memory;
    /// writes must be 4 KiB sector-aligned in both offset and length (returning `InvalidInput`
    /// otherwise). Returns `Unsupported` on backends that do not support direct I/O.
    Require,
}

/// Runtime-wide configuration passed to [`configure`](crate::config::configure).
///
/// Defaults to [`NetBackend::Auto`], [`FileBackend::Auto`], and a 256 × 64 KiB
/// registered slab pool (16 MiB).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IoConfig {
    pub(crate) net: NetBackend,
    pub(crate) file: FileBackend,
    pub(crate) slot_size: usize,
    pub(crate) slot_count: usize,
}

impl Default for IoConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl IoConfig {
    /// Creates an [`IoConfig`] with default settings.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            net: NetBackend::Auto,
            file: FileBackend::Auto,
            slot_size: DEFAULT_SLAB_SLOT_SIZE,
            slot_count: DEFAULT_SLAB_SLOT_COUNT,
        }
    }

    /// Sets the network backend for this Arty runtime.
    #[must_use]
    pub const fn net(mut self, backend: NetBackend) -> Self {
        self.net = backend;
        self
    }

    /// Sets the file backend for this Arty runtime.
    #[must_use]
    pub const fn file(mut self, backend: FileBackend) -> Self {
        self.file = backend;
        self
    }

    /// Configures the shared registered slab pool geometry.
    ///
    /// `slot_size` must be a power of two >= 4096.
    #[must_use]
    pub const fn slab_pool(mut self, slot_size: usize, slot_count: usize) -> Self {
        self.slot_size = slot_size;
        self.slot_count = slot_count;
        self
    }
}
