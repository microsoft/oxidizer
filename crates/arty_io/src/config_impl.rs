// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime-wide configuration and backend selection policies for [`crate`].

use std::fmt;

/// Default read chunk size when receiving into non-pooled buffers.
pub(crate) const DEFAULT_READ_CHUNK_SIZE: usize = 64 * 1024;

/// Selects which network I/O backend to use.
///
/// The default is [`NetBackend::Auto`], which selects the best general-purpose
/// backend for the host OS at runtime without non-additive Cargo features:
/// - **Windows**: Native Win32 IOCP by default, with Winsock RIO multiplexed on
///   the exact same primary IOCP port when requested per socket or via [`configure`](crate::config::configure).
/// - **Linux**: Native `io_uring` when `io_uring_setup` succeeds at runtime,
///   automatically falling back to `epoll` (`arty_mio`) in restricted containers or older kernels.
/// - **macOS / BSD**: `kqueue` (`arty_mio`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum NetBackend {
    /// Automatically selects the best backend for the host OS.
    #[default]
    Auto,
    /// Readiness-based I/O via `arty_mio`.
    ///
    /// Uses `epoll` on Linux, `kqueue` on macOS/BSD, and `AFD` on Windows.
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
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum FileBackend {
    /// Automatically selects the best file backend for the OS.
    ///
    /// - **Windows**: Windows 11 `IoRing` v3 (sharing the pinned slab pool with RIO)
    ///   when available, falling back to overlapped Win32 IOCP.
    /// - **Linux**: `io_uring` when active, falling back to Arty's blocking pool.
    /// - **Other Unix**: Arty's blocking pool.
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
    /// Shares the runtime's pinned slab pool with Winsock RIO for disk-to-network zero-copy.
    #[cfg(windows)]
    IoRing,
    /// Native Linux `io_uring` file I/O.
    #[cfg(target_os = "linux")]
    IoUring,
}

/// Controls unbuffered / direct-DMA file I/O.
///
/// Maps to `FILE_FLAG_NO_BUFFERING` on Windows and `O_DIRECT` on Unix.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DirectIo {
    /// Use ordinary OS page-cache buffered I/O (default).
    #[default]
    Off,
    /// Require direct unbuffered 4 KiB sector-aligned DMA.
    ///
    /// Unaligned caller buffers or offsets automatically bounce through aligned DMA memory.
    Require,
}

/// Geometry of the shared registered [`PinnedSlabPool`](crate::pool::PinnedSlabPool).
///
/// Configures the contiguous OS-pinned slab backing registered zero-copy backends
/// (RIO, `IoRing`, `io_uring`) and `RecvPool`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlabConfig {
    /// Size of each slot in bytes (power of two >= 4096).
    pub slot_size: usize,
    /// Number of contiguous OS-pinned slots.
    pub slot_count: usize,
}

impl Default for SlabConfig {
    fn default() -> Self {
        Self {
            slot_size: 64 * 1024,
            slot_count: 256, // 16 MiB contiguous pinned slab
        }
    }
}

/// Runtime-wide configuration passed to [`configure`](crate::config::configure).
///
/// Calling [`configure`](crate::config::configure) is completely optional — if omitted,
/// `arty_io` uses [`IoConfig::default()`] (`NetBackend::Auto`, `FileBackend::Auto`,
/// 256 × 64 KiB slab).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IoConfig {
    /// Default network backend for `Auto` endpoints.
    pub net: NetBackend,
    /// Default file backend for [`File::open`](crate::fs::File::open).
    pub file: FileBackend,
    /// Shared pinned slab geometry for registered backends.
    pub slab: SlabConfig,
}

impl IoConfig {
    /// Starts building an [`IoConfig`].
    #[must_use]
    pub fn builder() -> IoConfigBuilder {
        IoConfigBuilder { inner: Self::default() }
    }
}

/// Builder for [`IoConfig`].
#[derive(Clone, Copy, Debug, Default)]
pub struct IoConfigBuilder {
    inner: IoConfig,
}

impl IoConfigBuilder {
    /// Sets the default network backend for this Arty runtime.
    #[must_use]
    pub const fn net(mut self, backend: NetBackend) -> Self {
        self.inner.net = backend;
        self
    }

    /// Sets the default file backend for this Arty runtime.
    #[must_use]
    pub const fn file(mut self, backend: FileBackend) -> Self {
        self.inner.file = backend;
        self
    }

    /// Configures the shared registered slab pool geometry.
    ///
    /// `slot_size` must be a power of two >= 4096.
    #[must_use]
    pub const fn slab_pool(mut self, slot_size: usize, slot_count: usize) -> Self {
        self.inner.slab = SlabConfig { slot_size, slot_count };
        self
    }

    /// Finalizes the [`IoConfig`].
    #[must_use]
    pub const fn build(self) -> IoConfig {
        self.inner
    }
}

/// Concrete default backends active on this Arty runtime.
///
/// Reports resolved choices after OS capability probing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActiveBackends {
    /// Concrete default network backend resolved for [`NetBackend::Auto`].
    pub net: NetBackend,
    /// Concrete default file backend resolved for [`FileBackend::Auto`].
    pub file: FileBackend,
    /// Whether a registered zero-copy slab pool is active.
    pub registered_slab_available: bool,
}

/// Zero-copy vs shadow-copy diagnostics for registered I/O.
///
/// Tracks statistics for registered backends (Winsock RIO on Windows; `io_uring` on Linux).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RegisteredIoStats {
    /// Sends completed zero-copy from a registered slab slot.
    pub zero_copy_sends: u64,
    /// Sends that fell back to shadow-copying into a slab slot.
    ///
    /// Occurs for unregistered caller slices or slots locked by another concurrent send.
    pub shadow_copy_sends: u64,
    /// Shadow copies caused by concurrent slot lock contention.
    ///
    /// Occurs when cloned `BytesView` handles referencing the same slot are sent concurrently.
    pub lock_contention_shadow_copies: u64,
}

impl fmt::Display for ActiveBackends {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "net={:?}, file={:?}, registered_slab={}",
            self.net, self.file, self.registered_slab_available
        )
    }
}
