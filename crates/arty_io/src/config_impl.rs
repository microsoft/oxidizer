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
    /// Automatically choose the best general-purpose backend for the host OS.
    #[default]
    Auto,
    /// Readiness-based I/O via `arty_mio` (`epoll` on Linux, `kqueue` on macOS/BSD, AFD on Windows).
    Readiness,
    /// Native Win32 IOCP completion-based networking.
    #[cfg(windows)]
    Iocp,
    /// Native Winsock Registered I/O (RIO) backed by a shared OS-pinned slab pool.
    #[cfg(windows)]
    Rio,
    /// Native Linux `io_uring` (fails if blocked by seccomp/kernel when requested explicitly).
    #[cfg(target_os = "linux")]
    IoUring,
}

/// Selects which file I/O backend to use.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum FileBackend {
    /// Automatically choose the best available file backend for the host OS:
    /// - **Windows**: Windows 11 `IoRing` v3 (sharing the pinned slab pool with RIO)
    ///   when available, falling back to overlapped Win32 IOCP.
    /// - **Linux**: `io_uring` when active, falling back to Arty's blocking pool.
    /// - **Other Unix**: Arty's blocking pool.
    #[default]
    Auto,
    /// Positioned file I/O offloaded to Arty's blocking worker pool.
    BlockingPool,
    /// Native Win32 overlapped IOCP file I/O (supports `DirectIo` 4 KiB DMA).
    #[cfg(windows)]
    Iocp,
    /// Native Windows 11 `IoRing` v3 sharing the runtime's pinned slab pool with RIO.
    #[cfg(windows)]
    IoRing,
    /// Native Linux `io_uring` file I/O.
    #[cfg(target_os = "linux")]
    IoUring,
}

/// Controls unbuffered / direct-DMA file I/O (`FILE_FLAG_NO_BUFFERING` / `O_DIRECT`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DirectIo {
    /// Use ordinary OS page-cache buffered I/O (default).
    #[default]
    Off,
    /// Require direct unbuffered 4 KiB sector-aligned DMA (auto-bouncing unaligned caller buffers).
    Require,
}

/// Controls the shared [`PinnedSlabPool`](crate::pool::PinnedSlabPool) backing
/// registered zero-copy backends (RIO, `IoRing`, `io_uring`) and `RecvPool`.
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

/// Optional runtime-wide configuration passed to [`crate::config::configure`].
///
/// Calling [`crate::config::configure`] is completely optional — if omitted, `arty_io`
/// uses [`IoConfig::default()`] (`NetBackend::Auto`, `FileBackend::Auto`, 256 × 64 KiB slab).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct IoConfig {
    /// Default network backend for endpoints that do not specify `.backend(...)`.
    pub net: NetBackend,
    /// Default file backend for [`File::open`](crate::fs::File::open).
    pub file: FileBackend,
    /// Shared pinned slab pool geometry for registered backends and `RecvPool`.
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

    /// Configures the shared registered slab pool geometry (`slot_size` must be a power of two >= 4096).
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

/// Reports the concrete backends active on the current Arty runtime after OS capability probing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActiveBackends {
    /// Concrete default network backend resolved for [`NetBackend::Auto`].
    pub net: NetBackend,
    /// Concrete default file backend resolved for [`FileBackend::Auto`].
    pub file: FileBackend,
    /// Whether a registered zero-copy slab pool is active (RIO / `IoRing` / `io_uring`).
    pub registered_slab_available: bool,
}

/// Diagnostic zero-copy vs shadow-copy statistics for registered backends (Winsock RIO / `io_uring`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RegisteredIoStats {
    /// Sends completed zero-copy directly from a registered slab slot.
    pub zero_copy_sends: u64,
    /// Sends that fell back to shadow-copying into a registered slot (unregistered slice or locked shared slot).
    pub shadow_copy_sends: u64,
    /// Shadow copies specifically caused by concurrent exclusive slot lock contention (e.g., cloned `BytesView`).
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
