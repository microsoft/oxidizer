// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Linux `io_uring` + `epoll` backend module (`#[cfg(target_os = "linux")]`).
//!
//! Probes `io_uring` with tiered flags and `IORING_REGISTER_PROBE`:
//! - In `Auto` mode: runs native `io_uring` directly as `DriverRole::Primary` when
//!   permitted by kernel/seccomp, otherwise falls back cleanly to `epoll` (`arty_mio`)
//!   + `BlockingPool`.
//! - In explicit `NetBackend::IoUring` / `FileBackend::IoUring` mode: fails fast with
//!   the OS error (`EPERM`/`ENOSYS`/`Unsupported`).

#![cfg(target_os = "linux")]

mod sys;
pub(crate) mod uring;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Wake, Waker};
use std::thread::{self, JoinHandle};

use arty::io::ContextHandle;
use arty::task::Context;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use parking_lot::Mutex;
use thread_aware::{Thread, ThreadAware};

use self::uring::{UringCapabilities, UringEngine, probe_io_uring_capabilities};
use crate::config_impl::{FileBackend, IoConfig, NetBackend};
use crate::slab::PinnedSlabPool;

static URING_PROBE_CACHE: OnceLock<Result<UringCapabilities, String>> = OnceLock::new();

fn cached_uring_probe() -> io::Result<UringCapabilities> {
    match URING_PROBE_CACHE.get_or_init(|| probe_io_uring_capabilities().map_err(|e| e.to_string())) {
        Ok(caps) => Ok(*caps),
        Err(msg) => Err(io::Error::new(io::ErrorKind::Unsupported, msg.clone())),
    }
}

#[derive(Clone)]
pub(crate) struct LinuxIoContext {
    config: IoConfig,
    net: NetBackend,
    file: FileBackend,
    tx_pool: Option<PinnedSlabPool>,
    engine: Option<Arc<UringEngine>>,
}

impl std::fmt::Debug for LinuxIoContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinuxIoContext")
            .field("net", &self.net)
            .field("file", &self.file)
            .field("has_uring", &self.engine.is_some())
            .finish_non_exhaustive()
    }
}

impl ThreadAware for LinuxIoContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

struct UringWaker {
    engine: Arc<UringEngine>,
}

impl Wake for UringWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.engine.wake();
    }
}

struct SecondaryFault {
    failed: AtomicBool,
    error: Mutex<Option<io::Error>>,
}

impl SecondaryFault {
    fn new() -> Self {
        Self {
            failed: AtomicBool::new(false),
            error: Mutex::new(None),
        }
    }

    fn record(&self, err: io::Error) {
        let mut slot = self.error.lock();
        if slot.is_none() {
            *slot = Some(err);
        }
        self.failed.store(true, Ordering::Release);
    }

    fn take_if_failed(&self) -> Option<io::Error> {
        if !self.failed.load(Ordering::Acquire) {
            return None;
        }
        Some(
            self.error
                .lock()
                .take()
                .unwrap_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "Linux secondary io_uring driver failed")),
        )
    }
}

pub(crate) struct LinuxDriver {
    engine: Option<Arc<UringEngine>>,
    role: DriverRole,
    secondary_thread: Option<JoinHandle<()>>,
    secondary_fault: Option<Arc<SecondaryFault>>,
}

impl Driver for LinuxDriver {
    fn waker(&self) -> Waker {
        match &self.engine {
            Some(engine) => Waker::from(Arc::new(UringWaker {
                engine: Arc::clone(engine),
            })),
            None => Waker::noop().clone(),
        }
    }

    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        if self.role == DriverRole::Secondary {
            if let Some(fault) = &self.secondary_fault
                && let Some(err) = fault.take_if_failed()
            {
                return Err(DriverError::from_source(err));
            }
            return Ok(());
        }
        if let Some(engine) = &self.engine {
            engine.poll_cycle(Some(cycle.max_wait())).map_err(DriverError::from_source)?;
        }
        Ok(())
    }

    fn shutdown(mut self) -> Result<(), DriverError> {
        if let Some(engine) = &self.engine {
            engine.begin_shutdown();
        }
        if let Some(handle) = self.secondary_thread.take() {
            let _ = handle.join();
        }
        if let Some(engine) = &self.engine {
            engine.drain_after_shutdown();
        }
        Ok(())
    }
}

impl IoContext for LinuxIoContext {
    type ContextOptions = (IoConfig, NetBackend, FileBackend);
    type Driver = LinuxDriver;

    fn new((config, net, file): Self::ContextOptions) -> Self {
        Self {
            config,
            net,
            file,
            tx_pool: None,
            engine: None,
        }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        let needs_uring = self.net == NetBackend::IoUring || self.file == FileBackend::IoUring;
        if !needs_uring {
            return Ok(LinuxDriver {
                engine: None,
                role: options.role(),
                secondary_thread: None,
                secondary_fault: None,
            });
        }

        let rx_pool = PinnedSlabPool::new(self.config.rx_slot_size, self.config.rx_slot_count).map_err(DriverError::from_source)?;
        let tx_pool = PinnedSlabPool::new(self.config.tx_slot_size, self.config.tx_slot_count).map_err(DriverError::from_source)?;

        match options.role() {
            DriverRole::Primary => {
                let engine = UringEngine::new(rx_pool, tx_pool.clone(), thread::current().id()).map_err(DriverError::from_source)?;
                self.tx_pool = Some(tx_pool);
                self.engine = Some(Arc::clone(&engine));
                Ok(LinuxDriver {
                    engine: Some(engine),
                    role: DriverRole::Primary,
                    secondary_thread: None,
                    secondary_fault: None,
                })
            }
            DriverRole::Secondary => {
                // Create the ring on the dedicated waiter thread so `IORING_SETUP_SINGLE_ISSUER`
                // matches the thread calling `io_uring_enter`.
                let (tx, rx) = std::sync::mpsc::sync_channel::<io::Result<Arc<UringEngine>>>(1);
                let owner_waker = options.owner_waker().clone();
                let secondary_fault = Arc::new(SecondaryFault::new());
                let fault_bg = Arc::clone(&secondary_fault);
                let tx_pool_bg = tx_pool.clone();
                let handle = thread::Builder::new()
                    .name("arty-io-uring-secondary".into())
                    .spawn(move || match UringEngine::new(rx_pool, tx_pool_bg, thread::current().id()) {
                        Ok(engine) => {
                            let _ = tx.send(Ok(Arc::clone(&engine)));
                            while !engine.closed.load(Ordering::Acquire) {
                                match engine.poll_cycle(None) {
                                    Ok(true) => owner_waker.wake_by_ref(),
                                    Ok(false) => {}
                                    Err(err) => {
                                        engine.begin_shutdown();
                                        fault_bg.record(err);
                                        owner_waker.wake_by_ref();
                                        engine.drain_after_shutdown();
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                        }
                    })
                    .map_err(DriverError::from_source)?;

                let engine = rx
                    .recv()
                    .map_err(|e| DriverError::from_source(io::Error::other(e)))?
                    .map_err(DriverError::from_source)?;
                self.tx_pool = Some(tx_pool);
                self.engine = Some(Arc::clone(&engine));
                Ok(LinuxDriver {
                    engine: Some(engine),
                    role: DriverRole::Secondary,
                    secondary_thread: Some(handle),
                    secondary_fault: Some(secondary_fault),
                })
            }
        }
    }
}

fn resolve_linux_policy(config: IoConfig) -> io::Result<(NetBackend, FileBackend)> {
    let needs_probe = config.net == NetBackend::Auto
        || config.net == NetBackend::IoUring
        || config.file == FileBackend::Auto
        || config.file == FileBackend::IoUring;
    let uring_probe = if needs_probe {
        cached_uring_probe()
    } else {
        Err(io::Error::new(io::ErrorKind::Unsupported, "not probed"))
    };

    let net = match config.net {
        NetBackend::Auto => {
            if uring_probe.is_ok() {
                NetBackend::IoUring
            } else {
                NetBackend::Readiness
            }
        }
        NetBackend::IoUring => {
            uring_probe.as_ref().map_err(|e| io::Error::new(e.kind(), e.to_string()))?;
            NetBackend::IoUring
        }
        NetBackend::Readiness => NetBackend::Readiness,
    };

    let file = match config.file {
        FileBackend::Auto => {
            if uring_probe.is_ok() {
                FileBackend::IoUring
            } else {
                FileBackend::BlockingPool
            }
        }
        FileBackend::IoUring => {
            uring_probe.map_err(|e| io::Error::new(e.kind(), e.to_string()))?;
            FileBackend::IoUring
        }
        FileBackend::BlockingPool => FileBackend::BlockingPool,
    };

    Ok((net, file))
}

pub(crate) fn configure_linux(cx: &Context, config: IoConfig) -> io::Result<()> {
    let (net, file) = resolve_linux_policy(config)?;
    // If purely using `epoll` + `BlockingPool`, let `arty_mio` claim `DriverRole::Primary`.
    // Otherwise let `LinuxIoContext` (`io_uring`) claim `DriverRole::Primary` directly on the worker!
    if net == NetBackend::Readiness && file == FileBackend::BlockingPool {
        let _ = crate::arch::mio_readiness::mio_context(cx)?;
    }
    let ran = Arc::new(AtomicBool::new(false));
    let ran_bg = Arc::clone(&ran);
    let _handle = cx
        .io()
        .context::<LinuxIoContext>(move || {
            ran_bg.store(true, Ordering::Release);
            Ok((config, net, file))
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
    let config = IoConfig::default();
    let (net, file) = resolve_linux_policy(config)?;
    // Mirror `configure_linux`: if `io_uring` is unavailable on this host, register `arty_mio`
    // FIRST so a wait-capable driver claims `DriverRole::Primary` and idle workers park cleanly.
    if net == NetBackend::Readiness && file == FileBackend::BlockingPool {
        let _ = crate::arch::mio_readiness::mio_context(cx)?;
    }
    cx.io()
        .context::<LinuxIoContext>(move || Ok((config, net, file)))
        .map_err(io::Error::other)
}

impl LinuxIoContext {
    pub(crate) fn resolved_net_backend(&self) -> NetBackend {
        self.net
    }

    pub(crate) fn resolved_net_backend_for_addr(&self, addr: std::net::SocketAddr) -> NetBackend {
        if self.config.net == NetBackend::Auto && addr.is_ipv6() {
            return NetBackend::Readiness;
        }
        self.resolved_net_backend()
    }

    pub(crate) fn resolved_file_backend(&self) -> FileBackend {
        self.file
    }

    pub(crate) fn uring(&self) -> io::Result<Arc<UringEngine>> {
        self.engine
            .as_ref()
            .map(Arc::clone)
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "io_uring engine is not initialized on this worker"))
    }

    pub(crate) fn tx_pool(&self) -> Option<PinnedSlabPool> {
        self.tx_pool.clone()
    }
}
