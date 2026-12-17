// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Unified Windows I/O driver multiplexing **native Win32 IOCP**, **Winsock RIO**,
//! and **Windows 11 `IoRing` v3** onto **ONE** `DriverRole::Primary` IOCP port per
//! Arty worker and **ONE** shared [`PinnedSlabPool`].
//!
//! Because Winsock RIO delivers `RIO_CQ` wakeups via `RIO_IOCP_COMPLETION` to the
//! exact same IOCP handle, an application can freely mix IOCP sockets, RIO sockets,
//! and `IoRing` v3 files on the same worker with zero extra OS waiter threads and
//! verified Disk (`IoRing`) -> Network (`RIO`) zero-copy.

pub(crate) mod iocp;
pub(crate) mod ioring;
pub(crate) mod rio;

use std::ffi::c_void;
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};

use arty::io::ContextHandle;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use bytesbuf::{BytesBuf, BytesView, MemoryGuard};
use parking_lot::Mutex;
use smallvec::SmallVec;
use thread_aware::{Thread, ThreadAware};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ABANDONED_WAIT_0, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, IN_ADDR_0, IPPROTO_TCP, LPFN_ACCEPTEX, LPFN_CONNECTEX, LPFN_DISCONNECTEX, RIO_BUF, RIO_BUFFERID, RIO_CQ,
    RIO_EXTENSION_FUNCTION_TABLE, RIO_IOCP_COMPLETION, RIO_NOTIFICATION_COMPLETION, RIO_NOTIFICATION_COMPLETION_0,
    RIO_NOTIFICATION_COMPLETION_0_1, RIO_RQ, RIORESULT, SIO_GET_EXTENSION_FUNCTION_POINTER, SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER,
    SOCK_STREAM, SOCKADDR_IN, SOCKET, SOCKET_ERROR, WSA_FLAG_OVERLAPPED, WSA_FLAG_REGISTERED_IO, WSA_IO_PENDING, WSADATA, WSAGetLastError,
    WSAID_ACCEPTEX, WSAID_CONNECTEX, WSAID_DISCONNECTEX, WSAID_MULTIPLE_RIO, WSAIoctl, WSASocketW, WSAStartup, closesocket,
};
use windows_sys::Win32::Storage::FileSystem::SetFileCompletionNotificationModes;
use windows_sys::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatusEx, OVERLAPPED, OVERLAPPED_ENTRY, PostQueuedCompletionStatus,
};
use windows_sys::Win32::System::Threading::INFINITE;

use crate::config::{ActiveBackends, FileBackend, IoConfig, NetBackend, RegisteredIoStats};
use crate::slab::{BorrowedSlotLock, PinnedRegion, PinnedSlabPool, RecvPool, SlabRegistry};

const WAKE_KEY: usize = 1;
const SHUTDOWN_KEY: usize = 2;
const OP_KEY: usize = 3;
const RIO_CQ_KEY: usize = 0x5249_4F43;

const FILE_SKIP_COMPLETION_PORT_ON_SUCCESS: u8 = 0x1;
const FILE_SKIP_SET_EVENT_ON_HANDLE: u8 = 0x2;

const DEFAULT_RIO_CQ_SIZE: u32 = 4096;

pub(crate) const RIO_INVALID_BUFFERID: RIO_BUFFERID = (u32::MAX as usize).cast_signed();
pub(crate) const RIO_INVALID_CQ: RIO_CQ = 0;
pub(crate) const RIO_INVALID_RQ: RIO_RQ = 0;

static WSA_INIT: Once = Once::new();

pub(crate) fn ensure_wsa() {
    WSA_INIT.call_once(|| {
        let mut data = std::mem::MaybeUninit::<WSADATA>::zeroed();
        // SAFETY: Valid `WSADATA` out-pointer for Winsock 2.2 startup.
        let rc = unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
        assert_eq!(rc, 0, "WSAStartup failed with {rc}");
    });
}

#[derive(Clone, Copy)]
pub(crate) struct PortHandle(pub(crate) usize);

impl PortHandle {
    #[inline]
    pub(crate) fn as_raw(self) -> HANDLE {
        ptr::with_exposed_provenance_mut(self.0)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RioFnTable(pub(crate) RIO_EXTENSION_FUNCTION_TABLE);

// SAFETY: `RIO_EXTENSION_FUNCTION_TABLE` holds immutable OS function pointers.
unsafe impl Send for RioFnTable {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for RioFnTable {}

fn load_rio_table() -> io::Result<RioFnTable> {
    ensure_wsa();
    // SAFETY: Temporary Winsock RIO socket solely to query `WSAID_MULTIPLE_RIO`.
    let sock = unsafe {
        WSASocketW(
            i32::from(AF_INET),
            SOCK_STREAM,
            IPPROTO_TCP,
            ptr::null(),
            0,
            WSA_FLAG_REGISTERED_IO | WSA_FLAG_OVERLAPPED,
        )
    };
    if sock == !0usize {
        return Err(io::Error::last_os_error());
    }
    let mut guid = WSAID_MULTIPLE_RIO;
    // SAFETY: `RIO_EXTENSION_FUNCTION_TABLE` is a plain C POD struct valid when zeroed.
    let mut table: RIO_EXTENSION_FUNCTION_TABLE = unsafe { std::mem::zeroed() };
    let mut bytes: u32 = 0;
    // SAFETY: Standard Winsock `WSAIoctl` query for `WSAID_MULTIPLE_RIO`.
    let rc = unsafe {
        WSAIoctl(
            sock,
            SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER,
            (&raw mut guid).cast(),
            u32::try_from(size_of_val(&guid)).expect("GUID fits u32"),
            (&raw mut table).cast(),
            u32::try_from(size_of_val(&table)).expect("table fits u32"),
            &raw mut bytes,
            ptr::null_mut(),
            None,
        )
    };
    let err = (rc == SOCKET_ERROR).then(io::Error::last_os_error);
    // SAFETY: Closing temporary query socket.
    unsafe {
        closesocket(sock);
    }
    if let Some(e) = err {
        return Err(e);
    }
    Ok(RioFnTable(table))
}

struct PinnedOverlapped(#[expect(dead_code, reason = "kept pinned for the lifetime of RIO_CQ")] Pin<Box<OVERLAPPED>>);

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "OVERLAPPED contains raw HANDLE fields but is exclusively kernel-owned while pinned"
)]
// SAFETY: `OVERLAPPED` is exclusively kernel-owned while pinned for `RIO_CQ` notifications.
unsafe impl Send for PinnedOverlapped {}

struct CqState {
    cq: RIO_CQ,
    _notify_overlapped: PinnedOverlapped,
}

#[derive(Default)]
pub(crate) struct RioStatsAtomic {
    pub(crate) zero_copy_sends: AtomicU64,
    pub(crate) shadow_copy_sends: AtomicU64,
    pub(crate) lock_contention_shadow_copies: AtomicU64,
}

/// Lazily initialized Winsock RIO subsystem multiplexed onto [`WinShared::port`].
pub(crate) struct RioEngine {
    pub(crate) fns: RioFnTable,
    cq_lock: Mutex<CqState>,
    pub(crate) slab_pool: PinnedSlabPool,
    pub(crate) recv_pool: RecvPool,
    pub(crate) registry: Arc<SlabRegistry<RIO_BUFFERID>>,
    pub(crate) stats: RioStatsAtomic,
}

impl std::fmt::Debug for RioEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RioEngine").finish_non_exhaustive()
    }
}

impl RioEngine {
    fn new(port: PortHandle, slab_pool: &PinnedSlabPool, recv_pool: RecvPool) -> io::Result<Arc<Self>> {
        let fns = load_rio_table()?;
        // SAFETY: `OVERLAPPED` is valid when zeroed; pinned for the lifetime of `RIO_CQ`.
        let notify_overlapped = Box::pin(unsafe { std::mem::zeroed::<OVERLAPPED>() });
        let notification = RIO_NOTIFICATION_COMPLETION {
            Type: RIO_IOCP_COMPLETION,
            Anonymous: RIO_NOTIFICATION_COMPLETION_0 {
                Iocp: RIO_NOTIFICATION_COMPLETION_0_1 {
                    IocpHandle: port.as_raw(),
                    CompletionKey: ptr::without_provenance_mut(RIO_CQ_KEY),
                    Overlapped: (&raw const *notify_overlapped).cast::<c_void>().cast_mut(),
                },
            },
        };
        let create_cq = fns
            .0
            .RIOCreateCompletionQueue
            .ok_or_else(|| io::Error::other("RIOCreateCompletionQueue unavailable"))?;
        // SAFETY: `notification` references `port` and `notify_overlapped`, both outliving `RIO_CQ`.
        let cq = unsafe { create_cq(DEFAULT_RIO_CQ_SIZE, &raw const notification) };
        if cq == RIO_INVALID_CQ {
            return Err(io::Error::last_os_error());
        }
        let notify_fn = fns.0.RIONotify.ok_or_else(|| io::Error::other("RIONotify unavailable"))?;
        // SAFETY: Fresh `RIO_CQ` has no armed notification yet.
        let notify_rc = unsafe { notify_fn(cq) };
        if notify_rc != 0 {
            if let Some(close_cq) = fns.0.RIOCloseCompletionQueue {
                // SAFETY: Cleanup CQ on notify failure.
                unsafe { close_cq(cq) };
            }
            return Err(io::Error::from_raw_os_error(notify_rc));
        }

        let registry = Arc::new(SlabRegistry::<RIO_BUFFERID>::new());
        let engine = Arc::new(Self {
            fns,
            cq_lock: Mutex::new(CqState {
                cq,
                _notify_overlapped: PinnedOverlapped(notify_overlapped),
            }),
            slab_pool: slab_pool.clone(),
            recv_pool,
            registry: Arc::clone(&registry),
            stats: RioStatsAtomic::default(),
        });

        let buf_id = engine.register_region(slab_pool.region())?;
        let _ = registry
            .register_pool(slab_pool, buf_id)
            .ok_or_else(|| io::Error::other("RIO SlabRegistry full"))?;
        Ok(engine)
    }

    #[inline]
    pub(crate) fn cq_handle(&self) -> RIO_CQ {
        self.cq_lock.lock().cq
    }

    pub(crate) fn register_region(&self, region: &PinnedRegion) -> io::Result<RIO_BUFFERID> {
        let register_fn = self
            .fns
            .0
            .RIORegisterBuffer
            .ok_or_else(|| io::Error::other("RIORegisterBuffer missing"))?;
        let deregister_fn = self
            .fns
            .0
            .RIODeregisterBuffer
            .ok_or_else(|| io::Error::other("RIODeregisterBuffer missing"))?;
        let len = u32::try_from(region.len()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // SAFETY: `region` is OS-committed pinned memory valid for `len` bytes until deregister hook runs.
        let id = unsafe { register_fn(region.base().as_ptr(), len) };
        if id == RIO_INVALID_BUFFERID {
            return Err(io::Error::last_os_error());
        }
        let raw_id = id.cast_unsigned();
        region.add_deregister_hook(move |_, _| {
            // SAFETY: Hook runs before `VirtualFree` while `raw_id` is still a valid `RIO_BUFFERID`.
            unsafe {
                deregister_fn(raw_id.cast_signed());
            }
        });
        Ok(id)
    }

    pub(crate) fn prepare_send_slice(
        &self,
        view: &BytesView,
        slice: &[u8],
    ) -> io::Result<(RIO_BUF, MemoryGuard, SmallVec<[BorrowedSlotLock; 4]>)> {
        let len_u32 = u32::try_from(slice.len()).unwrap_or(u32::MAX);
        if let Some(m) = self.registry.lookup(slice.as_ptr(), slice.len()) {
            // SAFETY: `self.registry` lives in `Arc<RioEngine>` inside `WinShared`, outliving all RIO ops.
            if let Some(locks) = unsafe { self.registry.try_lock_borrowed(m) } {
                self.stats.zero_copy_sends.fetch_add(1, Ordering::Relaxed);
                let rio_buf = RIO_BUF {
                    BufferId: m.meta,
                    Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
                    Length: len_u32,
                };
                return Ok((rio_buf, view.extend_lifetime(), locks));
            }
            self.stats.lock_contention_shadow_copies.fetch_add(1, Ordering::Relaxed);
        }

        self.stats.shadow_copy_sends.fetch_add(1, Ordering::Relaxed);
        let mut copy_buf = self
            .recv_pool
            .try_acquire_buf()
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "RIO pinned slab pool exhausted"))?;
        let copy_len = slice.len().min(copy_buf.remaining_capacity());
        copy_buf.put_slice(&slice[..copy_len]);
        let copy_view = copy_buf.into_view();
        let copy_slice = copy_view.first_slice();
        let m = self
            .registry
            .lookup(copy_slice.as_ptr(), copy_slice.len())
            .ok_or_else(|| io::Error::other("fresh RecvPool slot missing from RIO registry"))?;
        // SAFETY: `self.registry` outlives all RIO operations on this worker.
        let locks = unsafe { self.registry.try_lock_borrowed(m) }
            .ok_or_else(|| io::Error::other("freshly popped RecvPool slot was unexpectedly locked"))?;
        let rio_buf = RIO_BUF {
            BufferId: m.meta,
            Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
            Length: u32::try_from(copy_slice.len()).expect("slot len fits u32"),
        };
        Ok((rio_buf, copy_view.extend_lifetime(), locks))
    }

    pub(crate) fn prepare_recv_buf<A: std::alloc::Allocator + Clone + Send + 'static>(
        &self,
        buf: &mut BytesBuf<A>,
        max_len: usize,
    ) -> io::Result<(RIO_BUF, MemoryGuard, SmallVec<[BorrowedSlotLock; 4]>)> {
        let want = max_len.min(self.slab_pool.slot_size());
        if buf.remaining_capacity() == 0 {
            buf.reserve_in(want, &self.slab_pool);
        }
        let (ptr, cap) = {
            let unfilled = buf.first_unfilled_slice();
            (unfilled.as_ptr().cast::<u8>(), unfilled.len().min(want))
        };
        if let Some(m) = self.registry.lookup(ptr, cap) {
            // SAFETY: `self.registry` outlives every RIO op.
            if let Some(locks) = unsafe { self.registry.try_lock_borrowed(m) } {
                let rio_buf = RIO_BUF {
                    BufferId: m.meta,
                    Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
                    Length: u32::try_from(cap).expect("recv len fits u32"),
                };
                return Ok((rio_buf, buf.extend_lifetime(), locks));
            }
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pre-allocated unregistered BytesBuf passed to direct prepare_recv_buf",
        ))
    }

    /// Non-blocking user-space `RIODequeueCompletion` drain without touching `RIONotify`.
    pub(crate) fn try_dequeue_ready(&self) -> io::Result<bool> {
        let mut results: [RIORESULT; 64] = std::array::from_fn(|_| RIORESULT {
            Status: 0,
            BytesTransferred: 0,
            SocketContext: 0,
            RequestContext: 0,
        });
        let dequeued = {
            let Some(guard) = self.cq_lock.try_lock() else {
                return Ok(false);
            };
            let dequeue_fn = self
                .fns
                .0
                .RIODequeueCompletion
                .ok_or_else(|| io::Error::other("RIODequeueCompletion missing"))?;
            // SAFETY: Single-consumer CQ serialized by `cq_lock`.
            unsafe { dequeue_fn(guard.cq, results.as_mut_ptr(), 64) }
        };
        if dequeued == u32::MAX {
            return Err(io::Error::other("RIODequeueCompletion returned RIO_CORRUPT_CQ"));
        }
        Self::dispatch_rio_results(&results[..dequeued as usize]);
        Ok(dequeued > 0)
    }

    fn dispatch_rio_results(results: &[RIORESULT]) {
        for r in results {
            if r.RequestContext != 0 {
                let ctx_addr = usize::try_from(r.RequestContext).expect("64-bit pointer fits usize");
                let op_ptr: *const RioOpState = ptr::with_exposed_provenance(ctx_addr);
                // SAFETY: Every RIO op converts `Arc<RioOpState>` via `Arc::into_raw` into `RequestContext`.
                let op = unsafe { Arc::from_raw(op_ptr) };
                let res = if r.Status == 0 {
                    Ok(r.BytesTransferred)
                } else {
                    Err(io::Error::from_raw_os_error(r.Status))
                };
                op.complete(res);
            }
        }
    }

    fn drain_rio_cq(&self) -> io::Result<bool> {
        let mut results: [RIORESULT; 256] = std::array::from_fn(|_| RIORESULT {
            Status: 0,
            BytesTransferred: 0,
            SocketContext: 0,
            RequestContext: 0,
        });
        let mut any = false;
        loop {
            let dequeued = {
                let guard = self.cq_lock.lock();
                let dequeue_fn = self
                    .fns
                    .0
                    .RIODequeueCompletion
                    .ok_or_else(|| io::Error::other("RIODequeueCompletion missing"))?;
                // SAFETY: Single-consumer CQ serialized by `cq_lock`.
                let n = unsafe { dequeue_fn(guard.cq, results.as_mut_ptr(), 256) };
                if n < 256 {
                    let notify_fn = self.fns.0.RIONotify.ok_or_else(|| io::Error::other("RIONotify missing"))?;
                    // SAFETY: CQ notification was discharged by IOCP `RIO_CQ_KEY`; valid to re-arm.
                    let notify_rc = unsafe { notify_fn(guard.cq) };
                    if notify_rc != 0 {
                        return Err(io::Error::from_raw_os_error(notify_rc));
                    }
                }
                n
            };
            if dequeued == u32::MAX {
                return Err(io::Error::other("RIODequeueCompletion returned RIO_CORRUPT_CQ"));
            }
            if dequeued > 0 {
                any = true;
                Self::dispatch_rio_results(&results[..dequeued as usize]);
            }
            if dequeued < 256 {
                break;
            }
        }
        Ok(any)
    }
}

impl Drop for RioEngine {
    fn drop(&mut self) {
        if let Some(close_cq) = self.fns.0.RIOCloseCompletionQueue {
            let cq = self.cq_lock.get_mut().cq;
            if cq != RIO_INVALID_CQ {
                // SAFETY: Final drop of `RioEngine`; closing owned `RIO_CQ`.
                unsafe {
                    close_cq(cq);
                }
            }
        }
    }
}

/// Shared worker state owned by [`WindowsIoContext`] and [`WindowsIoDriver`].
///
/// Holds the single worker IOCP port, shared `PinnedSlabPool`/`RecvPool`,
/// and lazily initialized Winsock RIO + Windows 11 `IoRing` v3 sub-engines.
pub(crate) struct WinShared {
    pub(crate) config: IoConfig,
    pub(crate) port: PortHandle,
    pub(crate) closed: AtomicBool,
    pub(crate) slab_pool: PinnedSlabPool,
    pub(crate) recv_pool: RecvPool,
    rio: OnceLock<Result<Arc<RioEngine>, String>>,
    ioring: OnceLock<Result<Arc<ioring::IoRingEngine>, String>>,
}

impl std::fmt::Debug for WinShared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinShared")
            .field("config", &self.config)
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl WinShared {
    pub(crate) fn associate(&self, handle: HANDLE) -> io::Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "Windows IOCP driver is closed"));
        }
        // SAFETY: Associating socket/file handle with live worker IOCP port.
        let port = unsafe { CreateIoCompletionPort(handle, self.port.as_raw(), OP_KEY, 0) };
        if port.is_null() {
            return Err(io::Error::last_os_error());
        }
        let flags = FILE_SKIP_COMPLETION_PORT_ON_SUCCESS | FILE_SKIP_SET_EVENT_ON_HANDLE;
        // SAFETY: Enabling synchronous completion skip on IOCP-associated handle.
        if unsafe { SetFileCompletionNotificationModes(handle, flags) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn rio(&self) -> io::Result<Arc<RioEngine>> {
        let res = self
            .rio
            .get_or_init(|| RioEngine::new(self.port, &self.slab_pool, self.recv_pool.clone()).map_err(|e| e.to_string()));
        match res {
            Ok(engine) => Ok(Arc::clone(engine)),
            Err(msg) => Err(io::Error::new(io::ErrorKind::Unsupported, msg.clone())),
        }
    }

    pub(crate) fn ioring(&self) -> io::Result<Arc<ioring::IoRingEngine>> {
        let res = self.ioring.get_or_init(|| {
            ioring::IoRingEngine::new(self.slab_pool.clone())
                .map(Arc::new)
                .map_err(|e| e.to_string())
        });
        match res {
            Ok(engine) => Ok(Arc::clone(engine)),
            Err(msg) => Err(io::Error::new(io::ErrorKind::Unsupported, msg.clone())),
        }
    }

    pub(crate) fn rio_stats(&self) -> RegisteredIoStats {
        match self.rio.get() {
            Some(Ok(engine)) => RegisteredIoStats {
                zero_copy_sends: engine.stats.zero_copy_sends.load(Ordering::Relaxed),
                shadow_copy_sends: engine.stats.shadow_copy_sends.load(Ordering::Relaxed),
                lock_contention_shadow_copies: engine.stats.lock_contention_shadow_copies.load(Ordering::Relaxed),
            },
            _ => RegisteredIoStats::default(),
        }
    }

    pub(crate) fn resolved_net_backend(&self) -> NetBackend {
        match self.config.net {
            NetBackend::Auto | NetBackend::Iocp => NetBackend::Iocp,
            NetBackend::Rio => NetBackend::Rio,
            NetBackend::Readiness => NetBackend::Readiness,
        }
    }

    pub(crate) fn resolved_file_backend(&self) -> FileBackend {
        match self.config.file {
            FileBackend::Auto => {
                if self.ioring().is_ok() {
                    FileBackend::IoRing
                } else {
                    FileBackend::Iocp
                }
            }
            other => other,
        }
    }

    pub(crate) fn active_backends(&self) -> ActiveBackends {
        ActiveBackends {
            net: self.resolved_net_backend(),
            file: self.resolved_file_backend(),
            registered_slab_available: true,
        }
    }
}

impl Drop for WinShared {
    fn drop(&mut self) {
        // Drop `rio` (`RIO_CQ`) BEFORE closing the IOCP handle it references!
        let _ = self.rio.take();
        let _ = self.ioring.take();
        let raw = self.port.as_raw();
        if !raw.is_null() && raw != INVALID_HANDLE_VALUE {
            // SAFETY: Final drop of `WinShared`; closing owned IOCP handle once.
            unsafe {
                CloseHandle(raw);
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct WindowsIoContext {
    config: IoConfig,
    shared: Option<Arc<WinShared>>,
}

impl fmt::Debug for WindowsIoContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowsIoContext")
            .field("attached", &self.shared.is_some())
            .field("config", &self.config)
            .finish()
    }
}

impl ThreadAware for WindowsIoContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl WindowsIoContext {
    pub(crate) fn shared(&self) -> io::Result<&Arc<WinShared>> {
        self.shared
            .as_ref()
            .ok_or_else(|| io::Error::other("WindowsIoContext is not attached to an Arty worker driver"))
    }
}

impl IoContext for WindowsIoContext {
    type ContextOptions = IoConfig;
    type Driver = WindowsIoDriver;

    fn new(options: Self::ContextOptions) -> Self {
        ensure_wsa();
        Self {
            config: options,
            shared: None,
        }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        // SAFETY: Creating one unified IOCP handle per Arty worker.
        let raw = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 0) };
        if raw.is_null() {
            return Err(DriverError::from_source(io::Error::last_os_error()));
        }
        let slab_pool = PinnedSlabPool::new(self.config.slab.slot_size, self.config.slab.slot_count).map_err(DriverError::from_source)?;
        let recv_pool = RecvPool::new(slab_pool.clone());
        let shared = Arc::new(WinShared {
            config: self.config,
            port: PortHandle(raw.expose_provenance()),
            closed: AtomicBool::new(false),
            slab_pool,
            recv_pool,
            rio: OnceLock::new(),
            ioring: OnceLock::new(),
        });

        // Eagerly validate explicit RIO / IoRing requirements during driver setup so unsupported hosts fail fast.
        if self.config.net == NetBackend::Rio {
            shared.rio().map_err(DriverError::from_source)?;
        }
        if self.config.file == FileBackend::IoRing {
            shared.ioring().map_err(DriverError::from_source)?;
        }

        self.shared = Some(Arc::clone(&shared));

        let secondary_thread = match options.role() {
            DriverRole::Primary => None,
            DriverRole::Secondary => {
                let bg = Arc::clone(&shared);
                let owner_waker = options.owner_waker().clone();
                let handle = thread::Builder::new()
                    .name("arty-io-win-secondary".into())
                    .spawn(move || secondary_waiter_loop(&bg, &owner_waker))
                    .map_err(DriverError::from_source)?;
                Some(handle)
            }
        };

        Ok(WindowsIoDriver {
            shared,
            role: options.role(),
            secondary_thread,
        })
    }
}

pub(crate) fn configure_windows(cx: &arty::task::Context, config: IoConfig) -> io::Result<ActiveBackends> {
    // If user explicitly configured `NetBackend::Readiness`, initialize `MioContext` first so
    // `arty_mio` claims `DriverRole::Primary` for zero-hop readiness polling!
    if config.net == NetBackend::Readiness {
        let _ = crate::arch::mio_readiness::mio_context(cx)?;
    }
    let ran = Arc::new(AtomicBool::new(false));
    let ran_bg = Arc::clone(&ran);
    let handle = cx
        .io()
        .context::<WindowsIoContext>(move || {
            ran_bg.store(true, Ordering::Release);
            Ok(config)
        })
        .map_err(io::Error::other)?;
    if !ran.load(Ordering::Acquire) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "arty_io was already initialized on this runtime before configure() was called",
        ));
    }
    Ok(handle.shared()?.active_backends())
}

pub(crate) fn windows_context(cx: &arty::task::Context) -> io::Result<ContextHandle<WindowsIoContext>> {
    cx.io()
        .context::<WindowsIoContext>(|| Ok(IoConfig::default()))
        .map_err(io::Error::other)
}

struct WinWaker {
    shared: Arc<WinShared>,
}

impl Wake for WinWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.shared.closed.load(Ordering::Acquire) {
            // SAFETY: Valid IOCP handle; posting `WAKE_KEY`.
            unsafe {
                PostQueuedCompletionStatus(self.shared.port.as_raw(), 0, WAKE_KEY, ptr::null());
            }
        }
    }
}

pub(crate) struct WindowsIoDriver {
    shared: Arc<WinShared>,
    role: DriverRole,
    secondary_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for WindowsIoDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WindowsIoDriver").field("role", &self.role).finish_non_exhaustive()
    }
}

impl Driver for WindowsIoDriver {
    fn waker(&self) -> Waker {
        Waker::from(Arc::new(WinWaker {
            shared: Arc::clone(&self.shared),
        }))
    }

    fn execute_cycle(&mut self, cycle: &mut Cycle) -> Result<(), DriverError> {
        if self.role == DriverRole::Secondary {
            return Ok(());
        }
        let timeout_ms = if cycle.max_wait().is_zero() {
            0
        } else {
            u32::try_from(cycle.max_wait().as_millis()).unwrap_or(u32::MAX - 1)
        };
        drain_iocp(&self.shared, timeout_ms, None).map_err(DriverError::from_source)?;
        Ok(())
    }

    fn shutdown(mut self) -> Result<(), DriverError> {
        self.shared.closed.store(true, Ordering::Release);
        // SAFETY: Waking secondary waiter thread to exit cleanly.
        unsafe {
            PostQueuedCompletionStatus(self.shared.port.as_raw(), 0, SHUTDOWN_KEY, ptr::null());
        }
        if let Some(handle) = self.secondary_thread.take() {
            let _ = handle.join();
        }
        Ok(())
    }
}

fn secondary_waiter_loop(shared: &Arc<WinShared>, owner_waker: &Waker) {
    while !shared.closed.load(Ordering::Acquire) {
        match drain_iocp(shared, INFINITE, Some(owner_waker)) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
}

fn drain_iocp(shared: &Arc<WinShared>, timeout_ms: u32, owner_waker: Option<&Waker>) -> io::Result<bool> {
    let mut entries: [OVERLAPPED_ENTRY; 64] = std::array::from_fn(|_| OVERLAPPED_ENTRY {
        lpCompletionKey: 0,
        lpOverlapped: ptr::null_mut(),
        Internal: 0,
        dwNumberOfBytesTransferred: 0,
    });
    let mut count: u32 = 0;
    // SAFETY: `entries` is valid for 64 outputs on live worker IOCP handle.
    let ok = unsafe { GetQueuedCompletionStatusEx(shared.port.as_raw(), entries.as_mut_ptr(), 64, &raw mut count, timeout_ms, 0) };
    if ok == 0 {
        let err = io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0);
        if code == 258 {
            return Ok(false);
        }
        if code == ERROR_ABANDONED_WAIT_0.cast_signed() {
            return Ok(true);
        }
        return Err(err);
    }

    let mut shutdown = false;
    let mut woke_any = false;
    for entry in entries.iter().take(count as usize) {
        match entry.lpCompletionKey {
            SHUTDOWN_KEY => shutdown = true,
            RIO_CQ_KEY => {
                if let Some(Ok(rio)) = shared.rio.get()
                    && rio.drain_rio_cq()?
                {
                    woke_any = true;
                }
            }
            OP_KEY if !entry.lpOverlapped.is_null() => {
                // SAFETY: Every `OP_KEY` submission leaked `Arc<OpState>` via `Arc::into_raw`.
                let op = unsafe { Arc::from_raw(entry.lpOverlapped.cast::<OpState>()) };
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_possible_wrap,
                    reason = "NTSTATUS occupies low 32 bits"
                )]
                let nt_status = entry.Internal as i32;
                let res = if nt_status >= 0 {
                    Ok(entry.dwNumberOfBytesTransferred)
                } else {
                    Err(ntstatus_to_io_error(nt_status))
                };
                op.complete(res);
                woke_any = true;
            }
            _ => {}
        }
    }
    if woke_any && let Some(owner) = owner_waker {
        owner.wake_by_ref();
    }
    Ok(shutdown)
}

#[inline]
fn ntstatus_to_io_error(nt_status: i32) -> io::Error {
    let status = nt_status.cast_unsigned();
    match status {
        0xC000_0120 => io::Error::from_raw_os_error(ERROR_OPERATION_ABORTED.cast_signed()),
        0xC000_0011 => io::Error::new(io::ErrorKind::UnexpectedEof, "STATUS_END_OF_FILE"),
        0xC000_020D => io::Error::new(io::ErrorKind::ConnectionReset, "STATUS_CONNECTION_RESET"),
        0xC000_0236 => io::Error::new(io::ErrorKind::ConnectionRefused, "STATUS_CONNECTION_REFUSED"),
        0xC000_0241 => io::Error::new(io::ErrorKind::ConnectionAborted, "STATUS_CONNECTION_ABORTED"),
        0xC000_013C | 0xC000_014B => io::Error::new(io::ErrorKind::BrokenPipe, "STATUS_PIPE_BROKEN"),
        _ => io::Error::from_raw_os_error(nt_status),
    }
}

struct OpInner {
    result: Option<io::Result<u32>>,
    waker: Option<Waker>,
    guard: Option<MemoryGuard>,
}

#[repr(C)]
pub(crate) struct OpState {
    overlapped: OVERLAPPED,
    inner: Mutex<OpInner>,
}

// SAFETY: `overlapped` is exclusively kernel-owned while in-flight; `inner` is mutex-protected.
unsafe impl Send for OpState {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for OpState {}

impl OpState {
    pub(crate) fn new(offset: u64, guard: Option<MemoryGuard>) -> Arc<Self> {
        // SAFETY: `OVERLAPPED` is valid when zeroed.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        #[expect(clippy::cast_possible_truncation, reason = "low 32 bits of 64-bit Win32 file offset")]
        {
            overlapped.Anonymous.Anonymous.Offset = offset as u32;
            overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        }
        Arc::new(Self {
            overlapped,
            inner: Mutex::new(OpInner {
                result: None,
                waker: None,
                guard,
            }),
        })
    }

    #[inline]
    pub(crate) fn overlapped_ptr(self: &Arc<Self>) -> *mut OVERLAPPED {
        Arc::as_ptr(self).cast::<OVERLAPPED>().cast_mut()
    }

    pub(crate) fn complete(&self, result: io::Result<u32>) {
        let waker = {
            let mut inner = self.inner.lock();
            inner.result = Some(result);
            inner.guard = None;
            inner.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

pub(crate) struct IocpOpFuture {
    handle: usize,
    op: Option<Arc<OpState>>,
    completed: bool,
}

impl IocpOpFuture {
    #[inline]
    pub(crate) fn ready(result: io::Result<u32>) -> Self {
        let op = OpState::new(0, None);
        op.complete(result);
        Self {
            handle: 0,
            op: Some(op),
            completed: true,
        }
    }

    #[inline]
    pub(crate) fn pending(handle: HANDLE, op: Arc<OpState>) -> Self {
        Self {
            handle: handle.expose_provenance(),
            op: Some(op),
            completed: false,
        }
    }
}

impl Future for IocpOpFuture {
    type Output = io::Result<u32>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let op = self.op.as_ref().expect("IocpOpFuture must not be polled after completion");
        let mut inner = op.inner.lock();
        if let Some(res) = inner.result.take() {
            drop(inner);
            self.completed = true;
            self.op = None;
            Poll::Ready(res)
        } else {
            inner.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

impl Drop for IocpOpFuture {
    fn drop(&mut self) {
        if !self.completed
            && let Some(op) = self.op.take()
        {
            let handle: HANDLE = ptr::with_exposed_provenance_mut(self.handle);
            // SAFETY: Cancelling in-flight overlapped op while kernel retains its `Arc<OpState>` + `MemoryGuard`.
            unsafe {
                CancelIoEx(handle, op.overlapped_ptr());
            }
        }
    }
}

pub(crate) fn finish_submit(handle: HANDLE, op: Arc<OpState>, sync_ok: bool, sync_bytes: u32, err_code: i32) -> IocpOpFuture {
    if sync_ok {
        // SAFETY: `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS` guarantees no IOCP packet.
        let _reclaimed = unsafe { Arc::from_raw(Arc::as_ptr(&op)) };
        return IocpOpFuture::ready(Ok(sync_bytes));
    }
    if err_code == ERROR_IO_PENDING.cast_signed() || err_code == WSA_IO_PENDING {
        return IocpOpFuture::pending(handle, op);
    }
    // SAFETY: Sync error; kernel rejected op and will never post an IOCP packet.
    let _reclaimed = unsafe { Arc::from_raw(Arc::as_ptr(&op)) };
    IocpOpFuture::ready(Err(io::Error::from_raw_os_error(err_code)))
}

struct RioOpInner {
    result: Option<io::Result<u32>>,
    waker: Option<Waker>,
    /// Released BEFORE `guard` on completion (declaration order).
    locks: SmallVec<[BorrowedSlotLock; 4]>,
    guard: Option<MemoryGuard>,
}

pub(crate) struct RioOpState {
    inner: Mutex<RioOpInner>,
}

impl RioOpState {
    pub(crate) fn new(guard: MemoryGuard, locks: SmallVec<[BorrowedSlotLock; 4]>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RioOpInner {
                result: None,
                waker: None,
                locks,
                guard: Some(guard),
            }),
        })
    }

    pub(crate) fn complete(&self, result: io::Result<u32>) {
        let waker = {
            let mut inner = self.inner.lock();
            inner.result = Some(result);
            inner.locks.clear();
            inner.guard = None;
            inner.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

pub(crate) struct RioOpFuture {
    op: Option<Arc<RioOpState>>,
    rio: Arc<RioEngine>,
}

impl RioOpFuture {
    #[inline]
    pub(crate) fn new(op: Arc<RioOpState>, rio: Arc<RioEngine>) -> Self {
        Self { op: Some(op), rio }
    }
}

impl Future for RioOpFuture {
    type Output = io::Result<u32>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let op = self.op.as_ref().expect("RioOpFuture must not be polled after completion");
        {
            let mut inner = op.inner.lock();
            if let Some(res) = inner.result.take() {
                drop(inner);
                self.op = None;
                return Poll::Ready(res);
            }
        }
        if self.rio.try_dequeue_ready().unwrap_or(false) {
            let mut inner = op.inner.lock();
            if let Some(res) = inner.result.take() {
                drop(inner);
                self.op = None;
                return Poll::Ready(res);
            }
        }
        let mut inner = op.inner.lock();
        if let Some(res) = inner.result.take() {
            drop(inner);
            self.op = None;
            Poll::Ready(res)
        } else {
            inner.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

pub(crate) fn load_accept_ex(socket: SOCKET) -> io::Result<LPFN_ACCEPTEX> {
    let mut guid = WSAID_ACCEPTEX;
    let mut func: LPFN_ACCEPTEX = None;
    let mut bytes: u32 = 0;
    // SAFETY: Standard Winsock `WSAIoctl` query for `AcceptEx`.
    let rc = unsafe {
        WSAIoctl(
            socket,
            SIO_GET_EXTENSION_FUNCTION_POINTER,
            (&raw mut guid).cast(),
            u32::try_from(size_of_val(&guid)).expect("GUID fits u32"),
            (&raw mut func).cast(),
            u32::try_from(size_of_val(&func)).expect("fn ptr fits u32"),
            &raw mut bytes,
            ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR || func.is_none() {
        return Err(io::Error::last_os_error());
    }
    Ok(func)
}

pub(crate) fn load_connect_ex(socket: SOCKET) -> io::Result<LPFN_CONNECTEX> {
    let mut guid = WSAID_CONNECTEX;
    let mut func: LPFN_CONNECTEX = None;
    let mut bytes: u32 = 0;
    // SAFETY: Standard Winsock `WSAIoctl` query for `ConnectEx`.
    let rc = unsafe {
        WSAIoctl(
            socket,
            SIO_GET_EXTENSION_FUNCTION_POINTER,
            (&raw mut guid).cast(),
            u32::try_from(size_of_val(&guid)).expect("GUID fits u32"),
            (&raw mut func).cast(),
            u32::try_from(size_of_val(&func)).expect("fn ptr fits u32"),
            &raw mut bytes,
            ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR || func.is_none() {
        return Err(io::Error::last_os_error());
    }
    Ok(func)
}

pub(crate) fn load_disconnect_ex(socket: SOCKET) -> io::Result<LPFN_DISCONNECTEX> {
    let mut guid = WSAID_DISCONNECTEX;
    let mut func: LPFN_DISCONNECTEX = None;
    let mut bytes: u32 = 0;
    // SAFETY: Standard Winsock `WSAIoctl` query for `DisconnectEx`.
    let rc = unsafe {
        WSAIoctl(
            socket,
            SIO_GET_EXTENSION_FUNCTION_POINTER,
            (&raw mut guid).cast(),
            u32::try_from(size_of_val(&guid)).expect("GUID fits u32"),
            (&raw mut func).cast(),
            u32::try_from(size_of_val(&func)).expect("fn ptr fits u32"),
            &raw mut bytes,
            ptr::null_mut(),
            None,
        )
    };
    if rc == SOCKET_ERROR || func.is_none() {
        return Err(io::Error::last_os_error());
    }
    Ok(func)
}

/// Performs overlapped `DisconnectEx` graceful shutdown on an IOCP-associated Winsock socket
/// (works for both IOCP and Winsock RIO sockets, where synchronous `shutdown()` is forbidden).
pub(crate) async fn disconnect_ex_socket(socket: SOCKET) -> io::Result<()> {
    let disconnect_fn = load_disconnect_ex(socket)?.ok_or_else(|| io::Error::other("DisconnectEx function pointer unavailable"))?;
    let fut = {
        let op = OpState::new(0, None);
        let ov = Arc::into_raw(Arc::clone(&op)).cast::<OVERLAPPED>().cast_mut();
        // SAFETY: Valid IOCP-associated Winsock socket and pinned `OVERLAPPED` in `op`.
        let ok = unsafe { disconnect_fn(socket, ov, 0, 0) };
        let err = if ok != 0 {
            0
        } else {
            // SAFETY: Reading Winsock error immediately after `DisconnectEx`.
            unsafe { WSAGetLastError() }
        };
        finish_submit(socket as HANDLE, op, ok != 0, 0, err)
    };
    let _ = fut.await?;
    Ok(())
}

pub(crate) fn to_sockaddr_in(addr: SocketAddr) -> io::Result<SOCKADDR_IN> {
    match addr {
        SocketAddr::V4(v4) => Ok(SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: v4.port().to_be(),
            sin_addr: IN_ADDR {
                S_un: IN_ADDR_0 {
                    S_addr: u32::from_ne_bytes(v4.ip().octets()),
                },
            },
            sin_zero: [0; 8],
        }),
        SocketAddr::V6(_) => Err(io::Error::new(io::ErrorKind::AddrNotAvailable, "IPv6 address support not enabled")),
    }
}

pub(crate) fn from_sockaddr_in(raw: &SOCKADDR_IN) -> SocketAddr {
    // SAFETY: Reading IPv4 4-byte address union field from valid `SOCKADDR_IN`.
    let octets = unsafe { raw.sin_addr.S_un.S_addr }.to_ne_bytes();
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), u16::from_be(raw.sin_port)))
}
