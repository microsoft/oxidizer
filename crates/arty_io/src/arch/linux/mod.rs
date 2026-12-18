// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Linux `io_uring` + `epoll` backend module (`#[cfg(target_os = "linux")]`).
//!
//! Probes `SYS_io_uring_setup` once at runtime inside Arty's `options_provider`:
//! - In `Auto` mode: uses `io_uring` when permitted by kernel/seccomp, otherwise
//!   falls back cleanly to `epoll` (`arty_mio`) without failing the runtime!
//! - In explicit `NetBackend::IoUring` mode: fails fast with the OS error (`EPERM`/`ENOSYS`).

#![cfg(target_os = "linux")]
#![allow(dead_code, reason = "Linux-only syscall surface compiled on Linux targets")]

use std::ffi::c_void;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arty::io::ContextHandle;
use arty::task::Context;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
use thread_aware::{Thread, ThreadAware};

use crate::config_impl::{FileBackend, IoConfig, NetBackend};
use crate::slab::{PinnedSlabPool, RecvPool};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoUringParams {
    sq_entries: u32,
    cq_entries: u32,
    flags: u32,
    sq_thread_cpu: u32,
    sq_thread_idle: u32,
    features: u32,
    wq_fd: u32,
    resv: [u32; 3],
    sq_off: [u32; 10],
    cq_off: [u32; 10],
}

/// Probes whether the Linux kernel + container seccomp policy allows `io_uring_setup`.
pub(crate) fn probe_io_uring() -> io::Result<()> {
    let mut params = IoUringParams::default();
    // SAFETY: Standard `SYS_io_uring_setup` capability probe with 8 entries; closed immediately on success.
    let fd = unsafe { libc::syscall(libc::SYS_io_uring_setup, 8u32, &raw mut params) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Closing freshly created ring fd immediately after capability probe.
    unsafe {
        libc::close(fd as i32);
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct LinuxIoContext {
    config: IoConfig,
    net: NetBackend,
    file: FileBackend,
    slab: Option<PinnedSlabPool>,
    recv_pool: Option<RecvPool>,
}

impl std::fmt::Debug for LinuxIoContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxIoContext")
            .field("net", &self.net)
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl ThreadAware for LinuxIoContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

pub(crate) struct LinuxDriver;

impl Driver for LinuxDriver {
    fn waker(&self) -> std::task::Waker {
        std::task::Waker::noop().clone()
    }

    fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
        Ok(())
    }

    fn shutdown(self) -> Result<(), DriverError> {
        Ok(())
    }
}

impl IoContext for LinuxIoContext {
    type ContextOptions = (IoConfig, NetBackend, FileBackend, Option<PinnedSlabPool>);
    type Driver = LinuxDriver;

    fn new((config, net, file, slab): Self::ContextOptions) -> Self {
        let recv_pool = slab.as_ref().map(|p| RecvPool::new(p.clone()));
        Self {
            config,
            net,
            file,
            slab,
            recv_pool,
        }
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Ok(LinuxDriver)
    }
}

fn resolve_linux_policy(config: IoConfig) -> io::Result<(NetBackend, FileBackend, Option<PinnedSlabPool>)> {
    let uring_ok = probe_io_uring();
    let net = match config.net {
        NetBackend::Auto => {
            if uring_ok.is_ok() {
                NetBackend::IoUring
            } else {
                NetBackend::Readiness
            }
        }
        NetBackend::IoUring => {
            uring_ok?;
            NetBackend::IoUring
        }
        NetBackend::Readiness => NetBackend::Readiness,
    };
    let file = match config.file {
        FileBackend::Auto => {
            if net == NetBackend::IoUring {
                FileBackend::IoUring
            } else {
                FileBackend::BlockingPool
            }
        }
        FileBackend::IoUring => {
            if net != NetBackend::IoUring {
                probe_io_uring()?;
            }
            FileBackend::IoUring
        }
        FileBackend::BlockingPool => FileBackend::BlockingPool,
    };
    let slab = Some(PinnedSlabPool::new(config.slot_size, config.slot_count)?);
    Ok((net, file, slab))
}

pub(crate) fn configure_linux(cx: &Context, config: IoConfig) -> io::Result<()> {
    let (net, file, slab) = resolve_linux_policy(config)?;
    // Ensure `arty_mio::MioContext` claims `DriverRole::Primary` for readiness I/O.
    let _ = crate::arch::mio_readiness::mio_context(cx)?;
    let ran = Arc::new(AtomicBool::new(false));
    let ran_bg = Arc::clone(&ran);
    let _handle = cx
        .io()
        .context::<LinuxIoContext>(move || {
            ran_bg.store(true, Ordering::Release);
            Ok((config, net, file, slab))
        })
        .map_err(io::Error::other)?;
    if !ran.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "arty_io was already initialized on this runtime before configure() was called",
        ));
    }
    Ok(())
}

pub(crate) fn linux_context(cx: &Context) -> io::Result<ContextHandle<LinuxIoContext>> {
    let _ = crate::arch::mio_readiness::mio_context(cx)?;
    cx.io()
        .context::<LinuxIoContext>(|| {
            let config = IoConfig::default();
            let (net, file, slab) = resolve_linux_policy(config)?;
            Ok((config, net, file, slab))
        })
        .map_err(io::Error::other)
}

impl LinuxIoContext {
    pub(crate) fn resolved_net_backend(&self) -> NetBackend {
        self.net
    }

    pub(crate) fn resolved_file_backend(&self) -> FileBackend {
        self.file
    }

    pub(crate) fn slab_pool(&self) -> Option<PinnedSlabPool> {
        self.slab.clone()
    }

    pub(crate) fn recv_pool(&self) -> Option<RecvPool> {
        self.recv_pool.clone()
    }
}
