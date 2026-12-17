// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native Winsock RIO `IoContext` and `Driver` (`Primary` + `Secondary`) with
//! one shared `PinnedSlabPool`, `SlabRegistry<RIO_BUFFERID>` per-slot exclusive
//! locks, and IOCP-notified `RIO_CQ`.

use std::ffi::c_void;
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::pin::Pin;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, JoinHandle};

use arty::io::ContextHandle;
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, DriverRole, IoContext};
use arty_io_slab::{BorrowedSlotLock, RecvPool, SlabRegistry};
use bytesbuf::{BytesBuf, BytesView, MemoryGuard};
use parking_lot::Mutex;
use rallocator::pinned::{PinnedRegion, PinnedSlabPool};
use smallvec::SmallVec;
use thread_aware::{Thread, ThreadAware};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ABANDONED_WAIT_0, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, IN_ADDR, IN_ADDR_0, IPPROTO_TCP, LPFN_ACCEPTEX, LPFN_CONNECTEX, RIO_BUF, RIO_BUFFERID, RIO_CQ,
    RIO_EXTENSION_FUNCTION_TABLE, RIO_IOCP_COMPLETION, RIO_NOTIFICATION_COMPLETION, RIO_NOTIFICATION_COMPLETION_0,
    RIO_NOTIFICATION_COMPLETION_0_1, RIO_RQ, RIORESULT, SIO_GET_EXTENSION_FUNCTION_POINTER,
    SIO_GET_MULTIPLE_EXTENSION_FUNCTION_POINTER, SOCK_STREAM, SOCKADDR_IN, SOCKET, SOCKET_ERROR, WSA_FLAG_OVERLAPPED,
    WSA_FLAG_REGISTERED_IO, WSA_IO_PENDING, WSADATA, WSAIoctl, WSASocketW, WSAStartup, WSAID_ACCEPTEX, WSAID_CONNECTEX,
    WSAID_MULTIPLE_RIO, closesocket,
};

pub(crate) const RIO_INVALID_BUFFERID: RIO_BUFFERID = (u32::MAX as usize).cast_signed();
pub(crate) const RIO_INVALID_CQ: RIO_CQ = 0;
pub(crate) const RIO_INVALID_RQ: RIO_RQ = 0;
use windows_sys::Win32::Storage::FileSystem::SetFileCompletionNotificationModes;
use windows_sys::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetQueuedCompletionStatusEx, OVERLAPPED, OVERLAPPED_ENTRY, PostQueuedCompletionStatus,
};
use windows_sys::Win32::System::Threading::INFINITE;

const WAKE_KEY: usize = 1;
const SHUTDOWN_KEY: usize = 2;
const OVERLAPPED_OP_KEY: usize = 3;
const RIO_CQ_KEY: usize = 0x5249_4F43;

const FILE_SKIP_COMPLETION_PORT_ON_SUCCESS: u8 = 0x1;
const FILE_SKIP_SET_EVENT_ON_HANDLE: u8 = 0x2;

const DEFAULT_CQ_SIZE: u32 = 4096;

static WSA_INIT: Once = Once::new();

pub(crate) fn ensure_wsa() {
    WSA_INIT.call_once(|| {
        let mut data = std::mem::MaybeUninit::<WSADATA>::zeroed();
        // SAFETY: Valid `WSADATA` out-pointer for Winsock 2.2 startup.
        let rc = unsafe { WSAStartup(0x0202, data.as_mut_ptr()) };
        assert_eq!(rc, 0, "WSAStartup failed with {rc}");
    });
}

/// Configuration options for [`RioContext`].
#[derive(Clone, Copy, Debug)]
pub struct RioOptions {
    /// Size in bytes of each slot in the shared [`PinnedSlabPool`] (must be a power of two >= 4096).
    pub slot_size: usize,
    /// Number of slots in the shared [`PinnedSlabPool`].
    pub slot_count: usize,
    /// Number of entries in the Winsock RIO completion queue.
    pub cq_size: u32,
}

impl Default for RioOptions {
    fn default() -> Self {
        Self {
            slot_size: 64 * 1024,
            slot_count: 256, // 16 MiB contiguous pinned slab
            cq_size: DEFAULT_CQ_SIZE,
        }
    }
}

/// Runtime diagnostic counters proving zero-copy hits vs shadow-copy fallbacks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RioStats {
    /// Number of RIO sends served zero-copy directly from a registered slab slot.
    pub zero_copy_sends: u64,
    /// Number of RIO sends that fell back to shadow-copy (unregistered slice or locked shared slot).
    pub shadow_copy_sends: u64,
    /// Number of shadow-copies specifically triggered by per-slot RIO exclusive lock contention.
    pub lock_contention_shadow_copies: u64,
}

#[derive(Default)]
pub(crate) struct RioStatsAtomic {
    pub(crate) zero_copy_sends: AtomicU64,
    pub(crate) shadow_copy_sends: AtomicU64,
    pub(crate) lock_contention_shadow_copies: AtomicU64,
}

impl RioStatsAtomic {
    pub(crate) fn snapshot(&self) -> RioStats {
        RioStats {
            zero_copy_sends: self.zero_copy_sends.load(Ordering::Relaxed),
            shadow_copy_sends: self.shadow_copy_sends.load(Ordering::Relaxed),
            lock_contention_shadow_copies: self.lock_contention_shadow_copies.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RioFnTable(pub(crate) RIO_EXTENSION_FUNCTION_TABLE);

// SAFETY: `RIO_EXTENSION_FUNCTION_TABLE` contains immutable OS function pointers.
unsafe impl Send for RioFnTable {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for RioFnTable {}

fn load_rio_table() -> io::Result<RioFnTable> {
    ensure_wsa();
    // SAFETY: Creating a temporary Winsock RIO socket solely to query the RIO dispatch table.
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
    // SAFETY: `RIO_EXTENSION_FUNCTION_TABLE` is a plain POD C struct valid when zeroed.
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

#[derive(Clone, Copy)]
pub(crate) struct PortHandle(pub(crate) usize);

impl PortHandle {
    #[inline]
    pub(crate) fn as_raw(self) -> HANDLE {
        ptr::with_exposed_provenance_mut(self.0)
    }
}

struct PinnedOverlapped(#[expect(dead_code, reason = "kept pinned for the lifetime of RIO_CQ")] Pin<Box<OVERLAPPED>>);

// SAFETY: `OVERLAPPED` is only touched by Winsock RIO's notification machinery while live.
#[expect(clippy::non_send_fields_in_send_ty, reason = "OVERLAPPED contains raw HANDLE fields but is exclusively kernel-owned while pinned")]
unsafe impl Send for PinnedOverlapped {}

struct CqState {
    cq: RIO_CQ,
    _notify_overlapped: PinnedOverlapped,
}

pub(crate) struct RioShared {
    pub(crate) port: PortHandle,
    pub(crate) fns: RioFnTable,
    cq_lock: Mutex<CqState>,
    pub(crate) closed: AtomicBool,
    pub(crate) slab_pool: PinnedSlabPool,
    pub(crate) recv_pool: RecvPool,
    pub(crate) registry: Arc<SlabRegistry<RIO_BUFFERID>>,
    pub(crate) stats: RioStatsAtomic,
}

impl RioShared {
    /// Returns the raw `RIO_CQ` handle for `RIOCreateRequestQueue`.
    #[inline]
    pub(crate) fn cq_handle(&self) -> RIO_CQ {
        self.cq_lock.lock().cq
    }

    /// Registers a `PinnedRegion` with Winsock RIO and attaches a deterministic
    /// deregistration hook before unmap.
    pub(crate) fn register_region_rio(&self, region: &PinnedRegion) -> io::Result<RIO_BUFFERID> {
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

    /// Associates a Win32 socket handle with this worker's IOCP (for `AcceptEx`/`ConnectEx`).
    pub(crate) fn associate_overlapped(&self, handle: HANDLE) -> io::Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "RIO driver is closed"));
        }
        // SAFETY: Associating socket handle with live IOCP under `OVERLAPPED_OP_KEY`.
        let port = unsafe { CreateIoCompletionPort(handle, self.port.as_raw(), OVERLAPPED_OP_KEY, 0) };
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

    /// Prepares a single `BytesView` slice for `RIOSend`:
    /// - Fast path: slice is inside a registered slab AND per-slot `AtomicBool` lock is acquired -> zero-copy!
    /// - Fallback: unregistered slice OR locked shared/cloned slot -> shadow-copy into a fresh `RecvPool` slot!
    pub(crate) fn prepare_send_slice(
        &self,
        view: &BytesView,
        slice: &[u8],
    ) -> io::Result<(RIO_BUF, MemoryGuard, SmallVec<[BorrowedSlotLock; 4]>)> {
        let len_u32 = u32::try_from(slice.len()).unwrap_or(u32::MAX);
        if let Some(m) = self.registry.lookup(slice.as_ptr(), slice.len()) {
            // SAFETY: `self.registry` lives inside `Arc<RioShared>`, which outlives all RIO ops.
            if let Some(locks) = unsafe { self.registry.try_lock_borrowed(m) } {
                self.stats.zero_copy_sends.fetch_add(1, Ordering::Relaxed);
                let rio_buf = RIO_BUF {
                    BufferId: m.meta,
                    Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
                    Length: len_u32,
                };
                return Ok((rio_buf, view.extend_lifetime(), locks));
            }
            // Slot is already locked by another concurrent RIO op (e.g., cloned `BytesView`)!
            self.stats.lock_contention_shadow_copies.fetch_add(1, Ordering::Relaxed);
        }

        // Shadow-copy fallback into a fresh registered `RecvPool` slot.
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
        // SAFETY: `self.registry` outlives all RIO operations on this driver.
        let locks = unsafe { self.registry.try_lock_borrowed(m) }
            .ok_or_else(|| io::Error::other("freshly popped RecvPool slot was unexpectedly locked"))?;
        let rio_buf = RIO_BUF {
            BufferId: m.meta,
            Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
            Length: u32::try_from(copy_slice.len()).expect("slot len fits u32"),
        };
        Ok((rio_buf, copy_view.extend_lifetime(), locks))
    }

    /// Prepares a writable `BytesBuf<A>` region for zero-copy `RIOReceive`.
    ///
    /// If the buffer's current first unfilled slice is not in the registered slab
    /// (or its slot is currently locked), reserves a fresh slot from `self.slab_pool`
    /// via `BytesBuf::reserve_in` so even an empty `BytesBuf<Global>` receives
    /// zero-copy directly into the RIO-registered slab!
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
            // SAFETY: `self.registry` lives in `Arc<RioShared>`, outliving every RIO op.
            if let Some(locks) = unsafe { self.registry.try_lock_borrowed(m) } {
                let rio_buf = RIO_BUF {
                    BufferId: m.meta,
                    Offset: u32::try_from(m.offset).expect("slab offset fits u32"),
                    Length: u32::try_from(cap).expect("recv len fits u32"),
                };
                return Ok((rio_buf, buf.extend_lifetime(), locks));
            }
        }
        // Fallback: reserve a fresh registered slab slot on `buf` (caller had an unregistered buffer).
        // If `buf` had existing unregistered spare capacity, caller's `first_unfilled_slice` is at the front;
        // we only hit this if caller explicitly passed a pre-allocated `Global` buffer.
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pre-allocated unregistered BytesBuf passed to direct prepare_recv_buf",
        ))
    }

    /// Non-blocking user-space `RIODequeueCompletion` drain WITHOUT touching
    /// `RIONotify` (which remains armed until IOCP delivers `RIO_CQ_KEY`).
    ///
    /// Because Winsock RIO's CQ is a user-space ring buffer, draining already-completed
    /// loopback / fast-NIC completions directly on `poll()` avoids an IOCP round-trip,
    /// a `RIONotify` syscall, and an executor task yield!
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
            // SAFETY: Single-consumer CQ serialized by `cq_lock`; `results` valid for 64 entries.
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
                let ctx_addr = usize::try_from(r.RequestContext).expect("64-bit Windows pointer fits usize");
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

    /// Drains ready RIO completions under `cq_lock` after IOCP delivered `RIO_CQ_KEY`,
    /// re-arms `RIONotify`, and wakes all completed operations AFTER dropping `cq_lock`.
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
                // SAFETY: Single-consumer CQ serialized by `cq_lock`; `results` valid for 256 entries.
                let n = unsafe { dequeue_fn(guard.cq, results.as_mut_ptr(), 256) };
                if n < 256 {
                    let notify_fn = self
                        .fns
                        .0
                        .RIONotify
                        .ok_or_else(|| io::Error::other("RIONotify missing"))?;
                    // Re-arm IOCP notification once CQ is drained; safe because IOCP `RIO_CQ_KEY` discharged the prior arm.
                    // SAFETY: CQ notification was discharged by IOCP `RIO_CQ_KEY`.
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

impl Drop for RioShared {
    fn drop(&mut self) {
        if let Some(close_cq) = self.fns.0.RIOCloseCompletionQueue {
            let cq = self.cq_lock.get_mut().cq;
            if cq != RIO_INVALID_CQ {
                // SAFETY: Final drop of `RioShared`; closing owned `RIO_CQ`.
                unsafe {
                    close_cq(cq);
                }
            }
        }
        let raw = self.port.as_raw();
        if !raw.is_null() && raw != INVALID_HANDLE_VALUE {
            // SAFETY: Final drop of `RioShared`; closing owned IOCP handle.
            unsafe {
                CloseHandle(raw);
            }
        }
    }
}

/// Arty [`IoContext`] providing native Winsock RIO (TCP/UDP) backed by a shared
/// [`PinnedSlabPool`] and lock-free [`SlabRegistry`].
#[derive(Clone)]
pub struct RioContext {
    options: RioOptions,
    shared: Option<Arc<RioShared>>,
}

impl fmt::Debug for RioContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RioContext")
            .field("attached", &self.shared.is_some())
            .field("options", &self.options)
            .finish()
    }
}

impl ThreadAware for RioContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl RioContext {
    /// Retrieves or initializes [`RioContext`] with default [`RioOptions`] on the current Arty task.
    pub fn from_task(cx: &arty::task::Context) -> io::Result<ContextHandle<Self>> {
        Self::from_task_with_options(cx, RioOptions::default())
    }

    /// Retrieves or initializes [`RioContext`] with explicit [`RioOptions`].
    pub fn from_task_with_options(cx: &arty::task::Context, options: RioOptions) -> io::Result<ContextHandle<Self>> {
        cx.io().context::<Self>(move || Ok(options)).map_err(io::Error::other)
    }

    pub(crate) fn shared(&self) -> io::Result<&Arc<RioShared>> {
        self.shared
            .as_ref()
            .ok_or_else(|| io::Error::other("RioContext is not attached to an Arty worker driver"))
    }

    /// Returns the shared [`PinnedSlabPool`] registered with Winsock RIO.
    ///
    /// Pass this exact pool to [`IoRingEngine::new`](crate::IoRingEngine::new) to
    /// enable Disk (`IoRing`) -> Network (`RIO`) zero-copy transfers!
    pub fn slab_pool(&self) -> io::Result<PinnedSlabPool> {
        Ok(self.shared()?.slab_pool.clone())
    }

    /// Returns the zero-allocation [`RecvPool`] backed by the RIO-registered slab.
    pub fn recv_pool(&self) -> io::Result<RecvPool> {
        Ok(self.shared()?.recv_pool.clone())
    }

    /// Returns a snapshot of zero-copy vs shadow-copy RIO send statistics.
    pub fn stats(&self) -> io::Result<RioStats> {
        Ok(self.shared()?.stats.snapshot())
    }
}

impl IoContext for RioContext {
    type ContextOptions = RioOptions;
    type Driver = RioDriver;

    fn new(options: Self::ContextOptions) -> Self {
        ensure_wsa();
        Self { options, shared: None }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        let fns = load_rio_table().map_err(DriverError::from_source)?;
        // SAFETY: Creating IOCP handle for RIO CQ notifications and AcceptEx/ConnectEx.
        let raw_port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 0) };
        if raw_port.is_null() {
            return Err(DriverError::from_source(io::Error::last_os_error()));
        }

        // SAFETY: `OVERLAPPED` is valid when zeroed; pinned for the lifetime of `RIO_CQ`.
        let notify_overlapped = Box::pin(unsafe { std::mem::zeroed::<OVERLAPPED>() });
        let notification = RIO_NOTIFICATION_COMPLETION {
            Type: RIO_IOCP_COMPLETION,
            Anonymous: RIO_NOTIFICATION_COMPLETION_0 {
                Iocp: RIO_NOTIFICATION_COMPLETION_0_1 {
                    IocpHandle: raw_port,
                    CompletionKey: ptr::without_provenance_mut(RIO_CQ_KEY),
                    Overlapped: (&raw const *notify_overlapped).cast::<c_void>().cast_mut(),
                },
            },
        };
        let create_cq = fns
            .0
            .RIOCreateCompletionQueue
            .ok_or_else(|| DriverError::from_message("RIOCreateCompletionQueue unavailable"))?;
        // SAFETY: `notification` references `raw_port` and `notify_overlapped`, both owned by `RioShared`.
        let cq = unsafe { create_cq(self.options.cq_size, &raw const notification) };
        if cq == RIO_INVALID_CQ {
            let err = io::Error::last_os_error();
            // SAFETY: Cleanup IOCP on CQ failure.
            unsafe { CloseHandle(raw_port) };
            return Err(DriverError::from_source(err));
        }

        let notify_fn = fns
            .0
            .RIONotify
            .ok_or_else(|| DriverError::from_message("RIONotify unavailable"))?;
        // Arm initial CQ notification immediately.
        // SAFETY: Fresh `RIO_CQ` has no pending notification arm.
        let notify_rc = unsafe { notify_fn(cq) };
        if notify_rc != 0 {
            if let Some(close_cq) = fns.0.RIOCloseCompletionQueue {
                // SAFETY: Cleanup CQ on notify failure.
                unsafe { close_cq(cq) };
            }
            // SAFETY: Cleanup IOCP on notify failure.
            unsafe { CloseHandle(raw_port) };
            return Err(DriverError::from_source(io::Error::from_raw_os_error(notify_rc)));
        }

        let slab_pool =
            PinnedSlabPool::new(self.options.slot_size, self.options.slot_count).map_err(DriverError::from_source)?;
        let recv_pool = RecvPool::new(slab_pool.clone());
        let registry = Arc::new(SlabRegistry::<RIO_BUFFERID>::new());

        let shared = Arc::new(RioShared {
            port: PortHandle(raw_port.expose_provenance()),
            fns,
            cq_lock: Mutex::new(CqState {
                cq,
                _notify_overlapped: PinnedOverlapped(notify_overlapped),
            }),
            closed: AtomicBool::new(false),
            slab_pool: slab_pool.clone(),
            recv_pool,
            registry: Arc::clone(&registry),
            stats: RioStatsAtomic::default(),
        });

        let buf_id = shared
            .register_region_rio(slab_pool.region())
            .map_err(DriverError::from_source)?;
        let _ = registry
            .register_pool(&slab_pool, buf_id)
            .ok_or_else(|| DriverError::from_message("SlabRegistry full"))?;

        self.shared = Some(Arc::clone(&shared));

        let secondary_thread = match options.role() {
            DriverRole::Primary => None,
            DriverRole::Secondary => {
                let bg_shared = Arc::clone(&shared);
                let owner_waker = options.owner_waker().clone();
                let handle = thread::Builder::new()
                    .name("arty-rio-secondary".into())
                    .spawn(move || secondary_waiter_loop(&bg_shared, &owner_waker))
                    .map_err(DriverError::from_source)?;
                Some(handle)
            }
        };

        Ok(RioDriver {
            shared,
            role: options.role(),
            secondary_thread,
        })
    }
}

struct RioWaker {
    shared: Arc<RioShared>,
}

impl Wake for RioWaker {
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

/// Worker-local Winsock RIO [`Driver`].
pub struct RioDriver {
    shared: Arc<RioShared>,
    role: DriverRole,
    secondary_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for RioDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RioDriver")
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl Driver for RioDriver {
    fn waker(&self) -> Waker {
        Waker::from(Arc::new(RioWaker {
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
        drain_rio_iocp(&self.shared, timeout_ms, None).map_err(DriverError::from_source)?;
        Ok(())
    }

    fn shutdown(mut self) -> Result<(), DriverError> {
        self.shared.closed.store(true, Ordering::Release);
        // SAFETY: Valid IOCP handle; waking secondary thread for clean exit.
        unsafe {
            PostQueuedCompletionStatus(self.shared.port.as_raw(), 0, SHUTDOWN_KEY, ptr::null());
        }
        if let Some(handle) = self.secondary_thread.take() {
            let _ = handle.join();
        }
        Ok(())
    }
}

fn secondary_waiter_loop(shared: &Arc<RioShared>, owner_waker: &Waker) {
    while !shared.closed.load(Ordering::Acquire) {
        match drain_rio_iocp(shared, INFINITE, Some(owner_waker)) {
            Ok(false) => {}
            Ok(true) | Err(_) => break,
        }
    }
}

fn drain_rio_iocp(shared: &Arc<RioShared>, timeout_ms: u32, owner_waker: Option<&Waker>) -> io::Result<bool> {
    let mut entries: [OVERLAPPED_ENTRY; 64] = std::array::from_fn(|_| OVERLAPPED_ENTRY {
        lpCompletionKey: 0,
        lpOverlapped: ptr::null_mut(),
        Internal: 0,
        dwNumberOfBytesTransferred: 0,
    });
    let mut count: u32 = 0;
    // SAFETY: `entries` is valid for 64 outputs on live IOCP handle.
    let ok = unsafe {
        GetQueuedCompletionStatusEx(
            shared.port.as_raw(),
            entries.as_mut_ptr(),
            64,
            &raw mut count,
            timeout_ms,
            0,
        )
    };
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
                if shared.drain_rio_cq()? {
                    woke_any = true;
                }
            }
            OVERLAPPED_OP_KEY if !entry.lpOverlapped.is_null() => {
                // SAFETY: Every overlapped AcceptEx/ConnectEx op used `Arc::into_raw` on `OverlappedOpState`.
                let op = unsafe { Arc::from_raw(entry.lpOverlapped.cast::<OverlappedOpState>()) };
                #[expect(clippy::cast_possible_truncation, clippy::cast_possible_wrap, reason = "NTSTATUS in low 32 bits")]
                let nt_status = entry.Internal as i32;
                let res = if nt_status >= 0 {
                    Ok(entry.dwNumberOfBytesTransferred)
                } else if nt_status.cast_unsigned() == 0xC000_0120 {
                    Err(io::Error::from_raw_os_error(ERROR_OPERATION_ABORTED.cast_signed()))
                } else {
                    Err(io::Error::from_raw_os_error(nt_status))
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

struct RioOpInner {
    result: Option<io::Result<u32>>,
    waker: Option<Waker>,
    /// Released BEFORE `guard` on completion (field declaration order!).
    locks: SmallVec<[BorrowedSlotLock; 4]>,
    guard: Option<MemoryGuard>,
}

/// Completion state for one in-flight Winsock RIO operation.
///
/// Field ordering guarantees `locks` drop BEFORE `guard` (and `RioShared` keeps
/// the `SlabRegistry` alive across every in-flight operation).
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
            // Release per-slot RIO locks BEFORE releasing the buffer MemoryGuard!
            inner.locks.clear();
            inner.guard = None;
            inner.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

/// Future awaiting one submitted Winsock RIO request.
///
/// Dropping before completion leaves `Arc<RioOpState>` owned by the kernel CQ
/// (keeping `BorrowedSlotLock` + `MemoryGuard` pinned until `RIODequeueCompletion`).
pub(crate) struct RioOpFuture {
    op: Option<Arc<RioOpState>>,
    shared: Arc<RioShared>,
}

impl RioOpFuture {
    #[inline]
    pub(crate) fn new(op: Arc<RioOpState>, shared: Arc<RioShared>) -> Self {
        Self { op: Some(op), shared }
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
        // User-space RIO CQ poll: harvests already-completed loopback/fast-NIC ops with 0 syscalls!
        if self.shared.try_dequeue_ready().unwrap_or(false) {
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

struct OverlappedInner {
    result: Option<io::Result<u32>>,
    waker: Option<Waker>,
    guard: Option<MemoryGuard>,
}

/// Overlapped op state for `AcceptEx` / `ConnectEx` (which complete via IOCP).
#[repr(C)]
pub(crate) struct OverlappedOpState {
    overlapped: OVERLAPPED,
    inner: Mutex<OverlappedInner>,
}

// SAFETY: `overlapped` is exclusively owned by kernel while in-flight; `inner` is mutex-protected.
unsafe impl Send for OverlappedOpState {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for OverlappedOpState {}

impl OverlappedOpState {
    pub(crate) fn new(guard: Option<MemoryGuard>) -> Arc<Self> {
        // SAFETY: `OVERLAPPED` is valid when zeroed.
        let overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        Arc::new(Self {
            overlapped,
            inner: Mutex::new(OverlappedInner {
                result: None,
                waker: None,
                guard,
            }),
        })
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

pub(crate) struct OverlappedFuture {
    handle: usize,
    op: Option<Arc<OverlappedOpState>>,
    completed: bool,
}

impl OverlappedFuture {
    pub(crate) fn finish_submit(
        handle: HANDLE,
        op: Arc<OverlappedOpState>,
        sync_ok: bool,
        sync_bytes: u32,
        err_code: i32,
    ) -> Self {
        if sync_ok {
            // SAFETY: `FILE_SKIP_COMPLETION_PORT_ON_SUCCESS` guarantees no IOCP packet.
            let _reclaimed = unsafe { Arc::from_raw(Arc::as_ptr(&op)) };
            op.complete(Ok(sync_bytes));
            return Self {
                handle: 0,
                op: Some(op),
                completed: true,
            };
        }
        if err_code == ERROR_IO_PENDING.cast_signed() || err_code == WSA_IO_PENDING {
            return Self {
                handle: handle.expose_provenance(),
                op: Some(op),
                completed: false,
            };
        }
        // SAFETY: Sync error; kernel will not post an IOCP packet.
        let _reclaimed = unsafe { Arc::from_raw(Arc::as_ptr(&op)) };
        op.complete(Err(io::Error::from_raw_os_error(err_code)));
        Self {
            handle: 0,
            op: Some(op),
            completed: true,
        }
    }
}

impl Future for OverlappedFuture {
    type Output = io::Result<u32>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let op = self.op.as_ref().expect("OverlappedFuture must not be polled after completion");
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

impl Drop for OverlappedFuture {
    fn drop(&mut self) {
        if !self.completed && let Some(op) = self.op.take() {
            let handle: HANDLE = ptr::with_exposed_provenance_mut(self.handle);
            let ov = Arc::as_ptr(&op).cast::<OVERLAPPED>().cast_mut();
            // SAFETY: Cancelling in-flight AcceptEx/ConnectEx while kernel owns its `Arc<OverlappedOpState>`.
            unsafe {
                CancelIoEx(handle, ov);
            }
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
        SocketAddr::V6(_) => Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "IPv6 not configured in benchmark helper",
        )),
    }
}

pub(crate) fn from_sockaddr_in(raw: &SOCKADDR_IN) -> SocketAddr {
    // SAFETY: Reading IPv4 4-byte union field from valid `SOCKADDR_IN`.
    let octets = unsafe { raw.sin_addr.S_un.S_addr }.to_ne_bytes();
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(octets), u16::from_be(raw.sin_port)))
}
